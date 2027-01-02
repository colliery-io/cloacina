---
title: "cloacinactl Flags"
description: "Each command and flag of cloacinactl, generated from its command."
sidebar:
  order: 16
---

This page is generated from the command of `cloacinactl` (its `clap` definition). Do not edit it by hand. To write it again, run `angreal docs flags`. In CI, `angreal docs flags --check` fails when the page is different from the code.

Each flag has an anchor: the command path and the flag joined by `--`, for example `#cloacinactl--flag-name`. A default is the value that `--help` shows; `~` is the home folder of the user that runs the program.

A global flag works before or after any command.

## cloacinactl

Command-line interface for Cloacina task orchestration engine.

Commands: [`daemon`](#cloacinactl-daemon), [`server`](#cloacinactl-server), [`compiler`](#cloacinactl-compiler), [`package`](#cloacinactl-package), [`constructor`](#cloacinactl-constructor), [`workflow`](#cloacinactl-workflow), [`graph`](#cloacinactl-graph), [`reactor`](#cloacinactl-reactor), [`accumulator`](#cloacinactl-accumulator), [`execution`](#cloacinactl-execution), [`audit`](#cloacinactl-audit), [`tenant`](#cloacinactl-tenant), [`tenants-file`](#cloacinactl-tenants-file), [`key`](#cloacinactl-key), [`secret`](#cloacinactl-secret), [`trusted-key`](#cloacinactl-trusted-key), [`instance`](#cloacinactl-instance), [`backfill`](#cloacinactl-backfill), [`trigger`](#cloacinactl-trigger), [`status`](#cloacinactl-status), [`config`](#cloacinactl-config), [`admin`](#cloacinactl-admin), [`completions`](#cloacinactl-completions).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl--verbose"></a>`--verbose`, `-v` | — | — | Enable verbose logging.<br><br>Global. |
| <a id="cloacinactl--home"></a>`--home <HOME>` | `CLOACINA_HOME` | `~/.cloacina` | Cloacina home directory. Read from `CLOACINA_HOME` when the flag is not given.<br><br>Global. |
| <a id="cloacinactl--profile"></a>`--profile <PROFILE>` | — | — | Named profile from `~/.cloacina/config.toml`.<br><br>Global. |
| <a id="cloacinactl--server"></a>`--server <SERVER>` | — | — | Override the profile's server URL.<br><br>Global. |
| <a id="cloacinactl--api-key"></a>`--api-key <API_KEY>` | — | — | Override the profile's API key (accepts `env:VAR` or `file:PATH`).<br><br>Global. |
| <a id="cloacinactl--tenant"></a>`--tenant <TENANT>` | — | — | Tenant of the commands that act on a tenant. Replaces the tenant of the profile; without both, `public`. With `config profile set`, the tenant to store in the profile.<br><br>Global. |
| <a id="cloacinactl--json"></a>`--json` | — | — | Shortcut for `-o json`.<br><br>Global. |
| <a id="cloacinactl--output"></a>`--output <OUTPUT>`, `-o` | — | — | Output format (default table).<br><br>Values: `table`, `json`, `yaml`, `id`. Global. |
| <a id="cloacinactl--no-color"></a>`--no-color` | — | — | Disable ANSI colors.<br><br>Global. |

## cloacinactl daemon

Daemon — lightweight local scheduler.

Commands: [`start`](#cloacinactl-daemon-start), [`stop`](#cloacinactl-daemon-stop), [`status`](#cloacinactl-daemon-status), [`health`](#cloacinactl-daemon-health).

## cloacinactl daemon start

Run the daemon in the foreground.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-daemon-start--watch-dir"></a>`--watch-dir <WATCH_DIRS>` | — | — | Directories to watch for .cloacina packages (repeatable). |
| <a id="cloacinactl-daemon-start--poll-interval"></a>`--poll-interval <POLL_INTERVAL>` | — | — | Poll interval in milliseconds: the periodic reconcile and the cron poll interval. Not given: `daemon.poll_interval_ms` of config.toml, 500 by default (CLOACINA-T-1204). |
| <a id="cloacinactl-daemon-start--log-retention-days"></a>`--log-retention-days <LOG_RETENTION_DAYS>` | — | `14` | Number of daily-rotated log files to retain on disk. `0` disables pruning entirely (unbounded — explicit opt-out). Default 14 days. |

## cloacinactl daemon stop

Stop a running daemon via PID file + SIGTERM.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-daemon-stop--force"></a>`--force` | — | — | Send SIGKILL instead of SIGTERM. |

## cloacinactl daemon status

Rich status via the daemon's Unix socket.

No flags of its own.

## cloacinactl daemon health

Terse probe — exit 0 if up, 2 otherwise.

No flags of its own.

## cloacinactl server

Server — cloacina-server HTTP API.

Commands: [`start`](#cloacinactl-server-start), [`stop`](#cloacinactl-server-stop), [`status`](#cloacinactl-server-status), [`health`](#cloacinactl-server-health).

## cloacinactl server start

Start cloacina-server (execs the binary).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-server-start--bind"></a>`--bind <BIND>` | — | `127.0.0.1:8080` | — |
| <a id="cloacinactl-server-start--metrics-bind"></a>`--metrics-bind <METRICS_BIND>` | `CLOACINA_METRICS_BIND` | — | Address of a separate listener for `/metrics`. When set, `/metrics` is served only there and `--bind` answers 404 for it. |
| <a id="cloacinactl-server-start--database-url"></a>`--database-url <DATABASE_URL>` | `DATABASE_URL` | — | — |
| <a id="cloacinactl-server-start--bootstrap-key"></a>`--bootstrap-key <BOOTSTRAP_KEY>` | `CLOACINA_BOOTSTRAP_KEY` | — | — |
| <a id="cloacinactl-server-start--require-signatures"></a>`--require-signatures` | `CLOACINA_REQUIRE_SIGNATURES` | — | — |
| <a id="cloacinactl-server-start--default-executor"></a>`--default-executor <DEFAULT_EXECUTOR>` | `CLOACINA_DEFAULT_EXECUTOR` | — | Executor every task is dispatched to: `fleet` (execution-agent fleet) or `default` (in-process thread executor, needs single trust). Overrides `[server].default_executor` in config.toml when set. Not set: the server picks. |
| <a id="cloacinactl-server-start--single-trust"></a>`--single-trust` | `CLOACINA_SINGLE_TRUST` | — | Single trust: tenant code runs in the server process. Forwarded as `--single-trust`. Also on with `[server].single_trust = true` in config.toml. |
| <a id="cloacinactl-server-start--database-wait-timeout-s"></a>`--database-wait-timeout-s <DATABASE_WAIT_TIMEOUT_S>` | `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | — | Seconds the server waits at start for the database to accept a connection, with retries; `0` = one try. Overrides `[server].database_wait_timeout_s`. |
| <a id="cloacinactl-server-start--run-history-retention-days"></a>`--run-history-retention-days <RUN_HISTORY_RETENTION_DAYS>` | `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | — | Days to keep a finished run in the database; `0` keeps run history for ever. Overrides `[server].run_history_retention_days`. |
| <a id="cloacinactl-server-start--outbox-acked-retention-s"></a>`--outbox-acked-retention-s <OUTBOX_ACKED_RETENTION_S>` | `CLOACINA_OUTBOX_ACKED_RETENTION_S` | — | Seconds to keep an acked `delivery_outbox` row; `0` keeps the rows for ever. Overrides `[server].outbox_acked_retention_s`. |
| <a id="cloacinactl-server-start--retention-interval-s"></a>`--retention-interval-s <RETENTION_INTERVAL_S>` | `CLOACINA_RETENTION_INTERVAL_S` | — | Seconds between passes of the retention job. Overrides `[server].retention_interval_s`. |
| <a id="cloacinactl-server-start--task-output-max-bytes"></a>`--task-output-max-bytes <TASK_OUTPUT_MAX_BYTES>` | `CLOACINA_TASK_OUTPUT_MAX_BYTES` | — | Bytes of the end of each fleet task attempt's output that are kept; `0` keeps none. Overrides `[server].task_output_max_bytes`. |
| <a id="cloacinactl-server-start--task-output-retention-days"></a>`--task-output-retention-days <TASK_OUTPUT_RETENTION_DAYS>` | `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | — | Days to keep the stored output of a task attempt; `0` keeps it for ever. Overrides `[server].task_output_retention_days`. |
| <a id="cloacinactl-server-start--fleet-task-timeout-s"></a>`--fleet-task-timeout-s <FLEET_TASK_TIMEOUT_S>` | `CLOACINA_FLEET_TASK_TIMEOUT_S` | — | Time limit (seconds) of a fleet task that sets none of its own. Overrides `[server].fleet_task_timeout_s`. |
| <a id="cloacinactl-server-start--fleet-task-timeout-max-s"></a>`--fleet-task-timeout-max-s <FLEET_TASK_TIMEOUT_MAX_S>` | `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | — | Longest time limit (seconds) a fleet task can get. Overrides `[server].fleet_task_timeout_max_s`. |
| <a id="cloacinactl-server-start--alert-webhook-url"></a>`--alert-webhook-url <ALERT_WEBHOOK_URL>` | `CLOACINA_ALERT_WEBHOOK_URL` | — | URL that gets a JSON POST when a run ends. Overrides `[server].alert_webhook_url`. The URL can hold a token, so it goes to the server as an env var, not as an argument. |
| <a id="cloacinactl-server-start--alert-webhook-events"></a>`--alert-webhook-events <ALERT_WEBHOOK_EVENTS>` | `CLOACINA_ALERT_WEBHOOK_EVENTS` | — | Run outcomes that send an alert, comma-separated: `failed`, `completed`, `cancelled`, or `all`. Overrides `[server].alert_webhook_events`.<br><br>Takes a list separated by `,`. |
| <a id="cloacinactl-server-start--alert-webhook-timeout-s"></a>`--alert-webhook-timeout-s <ALERT_WEBHOOK_TIMEOUT_S>` | `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | — | Seconds allowed for one alert webhook request. Overrides `[server].alert_webhook_timeout_s`. |
| <a id="cloacinactl-server-start--alert-webhook-max-attempts"></a>`--alert-webhook-max-attempts <ALERT_WEBHOOK_MAX_ATTEMPTS>` | `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | — | The most sends of one alert before it is dropped. Overrides `[server].alert_webhook_max_attempts`. |
| <a id="cloacinactl-server-start--public-base-url"></a>`--public-base-url <PUBLIC_BASE_URL>` | `CLOACINA_PUBLIC_BASE_URL` | — | Public URL of the server, for the absolute links in an alert. Overrides `[server].public_base_url`. |
| <a id="cloacinactl-server-start--task-log-url-template"></a>`--task-log-url-template <TASK_LOG_URL_TEMPLATE>` | `CLOACINA_TASK_LOG_URL_TEMPLATE` | — | Template of the URL of a task's logs in your log stack, with the placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}`. The UI then shows a log link on each task. Overrides `[server].task_log_url_template`. |
| <a id="cloacinactl-server-start--verification-org-id"></a>`--verification-org-id <VERIFICATION_ORG_ID>` | `CLOACINA_VERIFICATION_ORG_ID` | — | Trusted organization id (UUID) of the server: with `--require-signatures`, a key of this organization is trusted for every tenant. Overrides `[server].verification_org_id`. |
| <a id="cloacinactl-server-start--reconcile-interval-s"></a>`--reconcile-interval-s <RECONCILE_INTERVAL_S>` | — | — | Seconds between passes of the reconciler that syncs the workflow registry with the database. Overrides `[server].reconcile_interval_s`. |
| <a id="cloacinactl-server-start--tenant-runner-cache-size"></a>`--tenant-runner-cache-size <TENANT_RUNNER_CACHE_SIZE>` | `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | — | Warning limit on per-tenant runners; none is stopped at the limit. Overrides `[server].tenant_runner_cache_size`. |
| <a id="cloacinactl-server-start--tenant-deletion-drain-timeout-s"></a>`--tenant-deletion-drain-timeout-s <TENANT_DELETION_DRAIN_TIMEOUT_S>` | `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | — | Seconds a tenant delete waits for running workflows to finish. Overrides `[server].tenant_deletion_drain_timeout_s`. |
| <a id="cloacinactl-server-start--log-retention-days"></a>`--log-retention-days <LOG_RETENTION_DAYS>` | — | — | Number of daily log files to keep under `--home`; `0` keeps them all. Overrides `[server].log_retention_days`. |
| <a id="cloacinactl-server-start--log-format"></a>`--log-format <LOG_FORMAT>` | `CLOACINA_LOG_FORMAT` | — | Format of the server's log lines on stderr: `text` or `json`. Overrides `[server].log_format`. |
| <a id="cloacinactl-server-start--agent-heartbeat-interval-s"></a>`--agent-heartbeat-interval-s <AGENT_HEARTBEAT_INTERVAL_S>` | `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | — | Heartbeat interval (seconds) that the server gives fleet agents. Overrides `[server].agent_heartbeat_interval_s`. |
| <a id="cloacinactl-server-start--agent-liveness-misses"></a>`--agent-liveness-misses <AGENT_LIVENESS_MISSES>` | `CLOACINA_AGENT_LIVENESS_MISSES` | — | Missed heartbeats before a fleet agent is dead and its work is taken back. Overrides `[server].agent_liveness_misses`. |
| <a id="cloacinactl-server-start--fleet-artifact-fetch-wait-s"></a>`--fleet-artifact-fetch-wait-s <FLEET_ARTIFACT_FETCH_WAIT_S>` | `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | — | Seconds a fleet task waits, per attempt, while agents cannot fetch its package artifact; `0` fails the attempt at the first failed fetch. Overrides `[server].fleet_artifact_fetch_wait_s`. |
| <a id="cloacinactl-server-start--fleet-poll-timeout-s"></a>`--fleet-poll-timeout-s <FLEET_POLL_TIMEOUT_S>` | `CLOACINA_FLEET_POLL_TIMEOUT_S` | — | Time limit (seconds) of one poll of a poll trigger on an agent. Overrides `[server].fleet_poll_timeout_s`. |
| <a id="cloacinactl-server-start--priority-aging-interval-s"></a>`--priority-aging-interval-s <PRIORITY_AGING_INTERVAL_S>` | `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` | — | The ageing interval of waiting work, in seconds; `0` = no ageing. Overrides `[server].priority_aging_interval_s`. |
| <a id="cloacinactl-server-start--context-warn-bytes"></a>`--context-warn-bytes <CONTEXT_WARN_BYTES>` | `CLOACINA_CONTEXT_WARN_BYTES` | — | Size in bytes above which a task context is logged as a warning; `0` = off. Overrides `[server].context_warn_bytes`. |
| <a id="cloacinactl-server-start--context-max-bytes"></a>`--context-max-bytes <CONTEXT_MAX_BYTES>` | `CLOACINA_CONTEXT_MAX_BYTES` | — | Largest size in bytes of a task context; `0` = no limit. Overrides `[server].context_max_bytes`. |
| <a id="cloacinactl-server-start--reactor-value-max-bytes"></a>`--reactor-value-max-bytes <REACTOR_VALUE_MAX_BYTES>` | `CLOACINA_REACTOR_VALUE_MAX_BYTES` | — | Largest size in bytes of one value into an accumulator of a reactor on an agent, and from it to its reactor; `0` = no limit. Overrides `[server].reactor_value_max_bytes`. |
| <a id="cloacinactl-server-start--reactor-checkpoint-warn-bytes"></a>`--reactor-checkpoint-warn-bytes <REACTOR_CHECKPOINT_WARN_BYTES>` | `CLOACINA_REACTOR_CHECKPOINT_WARN_BYTES` | — | Size in bytes above which the checkpoint of a reactor on an agent is logged as a warning; `0` = off. Overrides `[server].reactor_checkpoint_warn_bytes`. |
| <a id="cloacinactl-server-start--reactor-checkpoint-max-bytes"></a>`--reactor-checkpoint-max-bytes <REACTOR_CHECKPOINT_MAX_BYTES>` | `CLOACINA_REACTOR_CHECKPOINT_MAX_BYTES` | — | Largest size in bytes of the checkpoint of a reactor on an agent; a larger one is not stored. `0` = no limit. Overrides `[server].reactor_checkpoint_max_bytes`. |
| <a id="cloacinactl-server-start--reactor-queue-max-bytes"></a>`--reactor-queue-max-bytes <REACTOR_QUEUE_MAX_BYTES>` | `CLOACINA_REACTOR_QUEUE_MAX_BYTES` | — | Largest size in bytes of the values in the queue of a `sequential` reactor on an agent; `0` = no cap. Overrides `[server].reactor_queue_max_bytes`. |
| <a id="cloacinactl-server-start--cors-allowed-origins"></a>`--cors-allowed-origins <CORS_ALLOWED_ORIGINS>` | `CLOACINA_CORS_ALLOWED_ORIGINS` | — | CORS allowed origins, comma-separated; CORS is off unless set. Overrides `[server].cors_allowed_origins`.<br><br>Takes a list separated by `,`. |
| <a id="cloacinactl-server-start--cors-allowed-methods"></a>`--cors-allowed-methods <CORS_ALLOWED_METHODS>` | `CLOACINA_CORS_ALLOWED_METHODS` | — | CORS allowed methods, comma-separated. Overrides `[server].cors_allowed_methods`.<br><br>Takes a list separated by `,`. |
| <a id="cloacinactl-server-start--cors-allowed-headers"></a>`--cors-allowed-headers <CORS_ALLOWED_HEADERS>` | `CLOACINA_CORS_ALLOWED_HEADERS` | — | CORS allowed request headers, comma-separated. Overrides `[server].cors_allowed_headers`.<br><br>Takes a list separated by `,`. |
| <a id="cloacinactl-server-start--max-package-bytes"></a>`--max-package-bytes <MAX_PACKAGE_BYTES>` | `CLOACINA_MAX_PACKAGE_BYTES` | — | The largest package archive, in bytes, that an upload accepts. Overrides `[server].max_package_bytes`. |
| <a id="cloacinactl-server-start--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | — | The largest size, in bytes, that a package archive may unpack to. Overrides `[server].max_unpacked_bytes`. |
| <a id="cloacinactl-server-start--agent-key-lifetime-days"></a>`--agent-key-lifetime-days <AGENT_KEY_LIFETIME_DAYS>` | `CLOACINA_AGENT_KEY_LIFETIME_DAYS` | — | Days an agent key that the Kubernetes actuator mints stays valid. Overrides `[server].agent_key_lifetime_days`. |
| <a id="cloacinactl-server-start--agent-key-rotate-days"></a>`--agent-key-rotate-days <AGENT_KEY_ROTATE_DAYS>` | `CLOACINA_AGENT_KEY_ROTATE_DAYS` | — | Days left on an agent key at which the Kubernetes actuator replaces it. Overrides `[server].agent_key_rotate_days`. |
| <a id="cloacinactl-server-start--extra-ca-bundle"></a>`--extra-ca-bundle <PATH>` | `CLOACINA_EXTRA_CA_BUNDLE` | — | A PEM file of CA certificates that WASM plugins' outbound HTTPS calls trust in addition to the public roots. Overrides `[server].extra_ca_bundle`. |
| <a id="cloacinactl-server-start--tenants-file"></a>`--tenants-file <PATH>` | `CLOACINA_TENANTS_FILE` | — | A tenants file that declares tenants and their agent pools. The server applies it at start and each time its content changes. Overrides `[server].tenants_file`. |
| <a id="cloacinactl-server-start--tenants-file-poll-s"></a>`--tenants-file-poll-s <TENANTS_FILE_POLL_S>` | `CLOACINA_TENANTS_FILE_POLL_S` | — | Seconds between two reads of the tenants file. Overrides `[server].tenants_file_poll_s`. |
| <a id="cloacinactl-server-start--ui-login-methods"></a>`--ui-login-methods <UI_LOGIN_METHODS>` | `CLOACINA_UI_LOGIN_METHODS` | — | The sign-in tabs of the UI connect page, in order, separated by commas: `sso`, `password`, `key`. Overrides `[server].ui_login_methods`.<br><br>Takes a list separated by `,`. |

## cloacinactl server stop

Stop a locally-running server via PID file + SIGTERM.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-server-stop--force"></a>`--force` | — | — | Send SIGKILL instead of SIGTERM. |

## cloacinactl server status

Rich status via HTTP.

No flags of its own.

## cloacinactl server health

Terse HTTP /health probe — exit 0 if up, 2 otherwise.

No flags of its own.

## cloacinactl compiler

Compiler — cloacina-compiler build service (start/stop/status/health).

Commands: [`start`](#cloacinactl-compiler-start), [`stop`](#cloacinactl-compiler-stop), [`status`](#cloacinactl-compiler-status), [`health`](#cloacinactl-compiler-health).

## cloacinactl compiler start

Start cloacina-compiler (execs the binary).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-compiler-start--bind"></a>`--bind <BIND>` | — | `127.0.0.1:9000` | — |
| <a id="cloacinactl-compiler-start--metrics-bind"></a>`--metrics-bind <METRICS_BIND>` | `CLOACINA_COMPILER_METRICS_BIND` | — | Address of a separate listener for `/metrics`. When set, `/metrics` is served only there and `--bind` answers 404 for it. |
| <a id="cloacinactl-compiler-start--database-url"></a>`--database-url <DATABASE_URL>` | `DATABASE_URL` | — | — |
| <a id="cloacinactl-compiler-start--poll-interval-ms"></a>`--poll-interval-ms <POLL_INTERVAL_MS>` | — | — | Poll interval for new pending rows (milliseconds). |
| <a id="cloacinactl-compiler-start--heartbeat-interval-s"></a>`--heartbeat-interval-s <HEARTBEAT_INTERVAL_S>` | — | — | Heartbeat interval while building (seconds). |
| <a id="cloacinactl-compiler-start--stale-threshold-s"></a>`--stale-threshold-s <STALE_THRESHOLD_S>` | — | — | Threshold past which a stuck `building` row is reset (seconds). |
| <a id="cloacinactl-compiler-start--sweep-interval-s"></a>`--sweep-interval-s <SWEEP_INTERVAL_S>` | — | — | Sweeper loop interval (seconds). |
| <a id="cloacinactl-compiler-start--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | — | The largest size, in bytes, that a package archive may unpack to. Overrides `[compiler].max_unpacked_bytes`. |
| <a id="cloacinactl-compiler-start--python-platform"></a>`--python-platform <ARCH-OS>` | `CLOACINA_COMPILER_PYTHON_PLATFORMS` | — | Python packages: a platform to vendor dependencies for, as `<arch>-<os>`. Repeat it, or give a comma-separated list. Overrides `[compiler].python_platforms`.<br><br>Takes a list separated by `,`. |
| <a id="cloacinactl-compiler-start--python-version"></a>`--python-version <MAJOR.MINOR>` | `CLOACINA_COMPILER_PYTHON_VERSION` | — | Python packages: the Python version to vendor for, `major.minor`. Overrides `[compiler].python_version`. |
| <a id="cloacinactl-compiler-start--python-index-url"></a>`--python-index-url <URL>` | `CLOACINA_COMPILER_PYTHON_INDEX_URL` | — | Python packages: the package index that wheels are downloaded from. Overrides `[compiler].python_index_url`. The URL can hold a password, so it goes to the compiler as an env var, not as an argument. |
| <a id="cloacinactl-compiler-start--python-wheel-dir"></a>`--python-wheel-dir <DIR>` | `CLOACINA_COMPILER_PYTHON_WHEEL_DIR` | — | Python packages: a folder of wheel files. Overrides `[compiler].python_wheel_dir`. |
| <a id="cloacinactl-compiler-start--python-uv-cache-dir"></a>`--python-uv-cache-dir <DIR>` | `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR` | — | Python packages: the cache folder of `uv`. Overrides `[compiler].python_uv_cache_dir`. |
| <a id="cloacinactl-compiler-start--python-offline"></a>`--python-offline` | `CLOACINA_COMPILER_PYTHON_OFFLINE` | — | Python packages: vendor with no network. Or `[compiler].python_offline = true`. |
| <a id="cloacinactl-compiler-start--uv"></a>`--uv <PATH>` | `CLOACINA_UV` | — | Python packages: the `uv` program. Overrides `[compiler].uv`. |
| <a id="cloacinactl-compiler-start--tenant-schema"></a>`--tenant-schema <SCHEMA>` | `CLOACINA_TENANT_SCHEMA` | — | Build only this tenant's packages (one compiler per tenant). Overrides `[compiler].tenant_schema`. |
| <a id="cloacinactl-compiler-start--build-target"></a>`--build-target <TRIPLE>` | `CLOACINA_BUILD_TARGET` | — | Run as a per-target compiler that builds for this triple. Overrides `[compiler].build_target`. |
| <a id="cloacinactl-compiler-start--build-target-package"></a>`--build-target-package <NAME>` | `CLOACINA_BUILD_TARGET_PACKAGE` | — | With `--build-target`: build only this package. Overrides `[compiler].build_target_package`. |
| <a id="cloacinactl-compiler-start--cargo-flag"></a>`--cargo-flag <FLAG>` | — | — | A cargo flag added to the default list. Repeat it for each flag, for example `--cargo-flag --features --cargo-flag fast`. Overrides `[compiler].cargo_flags`. |
| <a id="cloacinactl-compiler-start--cargo-flags-replace"></a>`--cargo-flags-replace <FLAG>` | — | — | The whole cargo flag list, defaults replaced (it starts with the cargo subcommand, usually `build`). Repeat it for each flag, for example `--cargo-flags-replace build --cargo-flags-replace --lib --cargo-flags-replace --locked`. Overrides `[compiler].cargo_flags_replace`. |
| <a id="cloacinactl-compiler-start--cargo-target-dir"></a>`--cargo-target-dir <DIR>` | — | — | A shared cargo target folder for package builds. Overrides `[compiler].cargo_target_dir`. |
| <a id="cloacinactl-compiler-start--vendor-dir"></a>`--vendor-dir <DIR>` | `CLOACINA_COMPILER_VENDOR_DIR` | — | `CARGO_HOME` of the cargo build: a vendored cargo home. Overrides `[compiler].vendor_dir`. |
| <a id="cloacinactl-compiler-start--dev-workspace"></a>`--dev-workspace <DIR>` | `CLOACINA_COMPILER_DEV_WORKSPACE` | — | Dev only: a local cloacina workspace that builds patch to. Overrides `[compiler].dev_workspace`. |
| <a id="cloacinactl-compiler-start--allow-local-path"></a>`--allow-local-path <DIR>` | `CLOACINA_COMPILER_ALLOW_LOCAL_PATH` | — | A folder of this machine from which a package can use a provider or a crate by an absolute path. Repeat it, or give a comma-separated list. Overrides `[compiler].allow_local_paths`.<br><br>Takes a list separated by `,`. |
| <a id="cloacinactl-compiler-start--build-rlimit-cpu"></a>`--build-rlimit-cpu <SECONDS>` | `CLOACINA_COMPILER_BUILD_RLIMIT_CPU` | — | `RLIMIT_CPU` of the cargo build, CPU-seconds (Linux). Overrides `[compiler].build_rlimit_cpu`. |
| <a id="cloacinactl-compiler-start--build-rlimit-mem"></a>`--build-rlimit-mem <SIZE>` | `CLOACINA_COMPILER_BUILD_RLIMIT_MEM` | — | `RLIMIT_AS` of the cargo build: bytes, or a size with `K`, `M` or `G` (Linux). Overrides `[compiler].build_rlimit_mem`. |
| <a id="cloacinactl-compiler-start--build-rlimit-files"></a>`--build-rlimit-files <N>` | `CLOACINA_COMPILER_BUILD_RLIMIT_FILES` | — | `RLIMIT_NOFILE` of the cargo build (Linux). Overrides `[compiler].build_rlimit_files`. |
| <a id="cloacinactl-compiler-start--build-rlimit-procs"></a>`--build-rlimit-procs <N>` | `CLOACINA_COMPILER_BUILD_RLIMIT_PROCS` | — | `RLIMIT_NPROC` of the cargo build (Linux). Overrides `[compiler].build_rlimit_procs`. |
| <a id="cloacinactl-compiler-start--log-retention-days"></a>`--log-retention-days <DAYS>` | — | — | Daily log files to keep; `0` keeps all. Overrides `[compiler].log_retention_days`. |
| <a id="cloacinactl-compiler-start--extra-ca-bundle"></a>`--extra-ca-bundle <PATH>` | `CLOACINA_EXTRA_CA_BUNDLE` | — | A PEM file of CA certificates that WASM plugins' outbound HTTPS calls trust in addition to the public roots. Overrides `[compiler].extra_ca_bundle`. |

## cloacinactl compiler stop

Stop a locally-running compiler via PID file + SIGTERM.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-compiler-stop--force"></a>`--force` | — | — | Send SIGKILL instead of SIGTERM. |

## cloacinactl compiler status

Rich status via HTTP /v1/status. The counts are of the packages of the tenant that the compiler builds.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-compiler-status--addr"></a>`--addr <ADDR>` | — | — | The address of the compiler: the `--bind` of `compiler start`, or a URL. Default: `[compiler].local_addr` of `config.toml` (`127.0.0.1:9000`). A profile has no compiler address. |

## cloacinactl compiler health

Terse HTTP /health probe — exit 0 if up, 2 otherwise.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-compiler-health--addr"></a>`--addr <ADDR>` | — | — | The address of the compiler: the `--bind` of `compiler start`, or a URL. Default: `[compiler].local_addr` of `config.toml` (`127.0.0.1:9000`). A profile has no compiler address. |

## cloacinactl package

Package — build, pack, upload, and inspect .cloacina archives.

Commands: [`new`](#cloacinactl-package-new), [`build`](#cloacinactl-package-build), [`validate`](#cloacinactl-package-validate), [`pack`](#cloacinactl-package-pack), [`publish`](#cloacinactl-package-publish), [`upload`](#cloacinactl-package-upload), [`list`](#cloacinactl-package-list), [`inspect`](#cloacinactl-package-inspect), [`versions`](#cloacinactl-package-versions), [`activate`](#cloacinactl-package-activate), [`delete`](#cloacinactl-package-delete).

## cloacinactl package new

Scaffold a new canonical package source tree (Rust or Python).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-new-name"></a>`<NAME>` | — | — | Package name (e.g. data-pipeline).<br><br>Required. |
| <a id="cloacinactl-package-new--lang"></a>`--lang <LANG>` | — | `python` | Source language to scaffold.<br><br>Values: `python`, `rust`. |
| <a id="cloacinactl-package-new--kind"></a>`--kind <KIND>` | — | `workflow` | Package shape: workflow (default), graph, or cron.<br><br>Values: `workflow`, `graph`, `cron`. |
| <a id="cloacinactl-package-new--path"></a>`--path <PATH>` | — | — | Directory to create (default: ./&lt;name&gt;). |

## cloacinactl package build

Build the package source directory. Rust: cargo build. Python: lock the dependencies of pyproject.toml into requirements.lock, and with --vendor install them into vendor/&lt;platform&gt;/.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-build-dir"></a>`<DIR>` | — | — | Required. |
| <a id="cloacinactl-package-build--release"></a>`--release` | — | — | Rust packages: build in release profile (default is debug). |
| <a id="cloacinactl-package-build--vendor"></a>`--vendor` | — | — | Python packages: also install the dependencies into `vendor/<platform>/`, so the package ships them. Without it the build writes `requirements.lock` only, and the compiler vendors the dependencies when the package is published. |
| <a id="cloacinactl-package-build--python-version"></a>`--python-version <MAJOR.MINOR>` | — | `3.11` | Python packages: the Python version the dependencies are locked (and with `--vendor`, vendored) for. |
| <a id="cloacinactl-package-build--arch"></a>`--arch <ARCH>` | — | `both` | Python packages, with `--vendor`: the CPU architecture of the Linux agents to vendor for.<br><br>Values: `x86_64`, `aarch64`, `both`. |
| <a id="cloacinactl-package-build--platform"></a>`--platform <ARCH-OS>` | — | — | Python packages, with `--vendor`: a platform to vendor for, as `<arch>-<os>` (for example aarch64-macos). Repeat it for more than one. It replaces the platforms that `--arch` gives. |
| <a id="cloacinactl-package-build--locked"></a>`--locked` | — | — | Python packages: use the `requirements.lock` in the package as it is. Without it the build resolves the versions again. |
| <a id="cloacinactl-package-build--no-lock"></a>`--no-lock` | — | — | Python packages: read no `pyproject.toml`, write no lock file and do not touch `vendor/`. For a package whose `vendor/` is filled by hand. |

## cloacinactl package validate

Validate a package (source dir or .cloacina archive) against the canonical format without uploading.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-validate-path"></a>`<PATH>` | — | — | Package source directory or .cloacina archive.<br><br>Required. |
| <a id="cloacinactl-package-validate--python-version"></a>`--python-version <MAJOR.MINOR>` | — | — | Python packages: the Python version of the agents that run the package. `requires_python` and the vendored dependencies are checked against it. Default: the version the dependencies were vendored for, or 3.11. |
| <a id="cloacinactl-package-validate--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive may unpack to. A larger package is refused. Use the value of the server and the agents. Default: 524288000 (500 MiB). |

## cloacinactl package pack

fidius-pack the source directory into a .cloacina archive.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-pack-dir"></a>`<DIR>` | — | — | Required. |
| <a id="cloacinactl-package-pack--out"></a>`--out <OUT>` | — | — | Output path (default: &lt;name&gt;-&lt;version&gt;.cloacina in the current folder). |
| <a id="cloacinactl-package-pack--sign"></a>`--sign <KEY_FILE>` | — | — | Sign the archive with this key file and write the signature beside it, as &lt;archive&gt;.sig. The key file is an unencrypted Ed25519 private key in PKCS#8 PEM (`openssl genpkey -algorithm ed25519`) that only its owner can read. The key stays on this machine. |
| <a id="cloacinactl-package-pack--no-source"></a>`--no-source` | — | — | Do not record the source of the package. By default, a package packed in a git checkout gets `[metadata] source`: the remote URL with no credentials, the commit, the package folder in the repository, and whether the working tree has changes that are not committed. |
| <a id="cloacinactl-package-pack--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive may unpack to. A larger package is refused. Use the value of the server and the agents. Default: 524288000 (500 MiB). |

## cloacinactl package publish

build + pack + upload in one shot.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-publish-dir"></a>`<DIR>` | — | — | Required. |
| <a id="cloacinactl-package-publish--release"></a>`--release` | — | — | — |
| <a id="cloacinactl-package-publish--sign"></a>`--sign <KEY_FILE>` | — | — | Sign the archive with this key file and send the signature with the upload. The key file is an unencrypted Ed25519 private key in PKCS#8 PEM that only its owner can read. Only the signature goes to the server. |
| <a id="cloacinactl-package-publish--no-source"></a>`--no-source` | — | — | Do not record the source of the package (see `package pack`). |
| <a id="cloacinactl-package-publish--vendor"></a>`--vendor` | — | — | Python packages: also install the dependencies into `vendor/<platform>/`, so the package ships them. Without it the build writes `requirements.lock` only, and the compiler vendors the dependencies when the package is published. |
| <a id="cloacinactl-package-publish--python-version"></a>`--python-version <MAJOR.MINOR>` | — | `3.11` | Python packages: the Python version the dependencies are locked (and with `--vendor`, vendored) for. |
| <a id="cloacinactl-package-publish--arch"></a>`--arch <ARCH>` | — | `both` | Python packages, with `--vendor`: the CPU architecture of the Linux agents to vendor for.<br><br>Values: `x86_64`, `aarch64`, `both`. |
| <a id="cloacinactl-package-publish--platform"></a>`--platform <ARCH-OS>` | — | — | Python packages, with `--vendor`: a platform to vendor for, as `<arch>-<os>` (for example aarch64-macos). Repeat it for more than one. It replaces the platforms that `--arch` gives. |
| <a id="cloacinactl-package-publish--locked"></a>`--locked` | — | — | Python packages: use the `requirements.lock` in the package as it is. Without it the build resolves the versions again. |
| <a id="cloacinactl-package-publish--no-lock"></a>`--no-lock` | — | — | Python packages: read no `pyproject.toml`, write no lock file and do not touch `vendor/`. For a package whose `vendor/` is filled by hand. |
| <a id="cloacinactl-package-publish--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive may unpack to. A larger package is refused. Use the value of the server and the agents. Default: 524288000 (500 MiB). |

## cloacinactl package upload

Upload a pre-packed .cloacina archive. The signature file beside it (&lt;FILE&gt;.sig, written by `package pack --sign`) is sent with it when it is there.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-upload-file"></a>`<FILE>` | — | — | Required. |
| <a id="cloacinactl-package-upload--signature"></a>`--signature <SIG_FILE>` | — | — | Send this signature file with the archive, in place of &lt;FILE&gt;.sig. |

## cloacinactl package list

List installed packages.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-list--filter"></a>`--filter <FILTER>` | — | — | — |
| <a id="cloacinactl-package-list--needs-new-build"></a>`--needs-new-build` | — | — | Only the packages that need a new publish: built for another plugin interface than the server's release, and not carried over by a rebuild from their kept source. |
| <a id="cloacinactl-package-list--all-tenants"></a>`--all-tenants` | — | — | With `--needs-new-build`: the packages of every tenant (platform admin key). |

## cloacinactl package inspect

Fetch metadata for a single package.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-inspect-id"></a>`<ID>` | — | — | Required. |

## cloacinactl package versions

List every stored version of a package: the active one, versions that wait for a build or failed, and superseded ones.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-versions-name"></a>`<NAME>` | — | — | Package name.<br><br>Required. |

## cloacinactl package activate

Make an earlier built version of a package the active one. No rebuild. Executions that already run stay on the version they started with.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-activate-name"></a>`<NAME>` | — | — | Package name.<br><br>Required. |

## cloacinactl package delete

Uninstall a package.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-package-delete-id"></a>`<ID>` | — | — | Required. |
| <a id="cloacinactl-package-delete--force"></a>`--force` | — | — | — |

## cloacinactl constructor

Constructor — package a #[constructor] crate into a signed provider archive.

Commands: [`package`](#cloacinactl-constructor-package).

## cloacinactl constructor package

Build + assemble + (optionally sign) + pack a `#[constructor]` crate into a distributable `.cloacina` provider package.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-constructor-package-crate-dir"></a>`<CRATE_DIR>` | — | — | The constructor crate directory (contains Cargo.toml + the `#[constructor]` lib + a manifest-emitter bin).<br><br>Required. |
| <a id="cloacinactl-constructor-package--out"></a>`--out <OUT>` | — | — | Output archive path (default: `<name>-<version>.cloacina` in the CWD). |
| <a id="cloacinactl-constructor-package--sign-key"></a>`--sign-key <SIGN_KEY>` | — | — | Sign the package with this Ed25519 secret-key file (32 raw bytes). |
| <a id="cloacinactl-constructor-package--manifest-bin"></a>`--manifest-bin <MANIFEST_BIN>` | — | `emit_manifest` | Host binary in the crate that prints the provider manifest JSON (the `__provider_manifest()` emitter). |
| <a id="cloacinactl-constructor-package--debug"></a>`--debug` | — | — | Build the component in debug profile (default is release). |
| <a id="cloacinactl-constructor-package--native"></a>`--native` | — | — | Package a NATIVE host cdylib provider (loaded in-process, trusted) instead of a sandboxed WASM component (`wasm32-wasip2`, or `wasm32-wasip3` when the crate's `[package.metadata.cloacina]` has `wasm-target = "wasm32-wasip3"`). The crate must declare a `native` cargo feature + `fidius-core`/`fidius-macro` host deps. |

## cloacinactl workflow

Workflow — named task DAGs registered in packages.

Commands: [`list`](#cloacinactl-workflow-list), [`inspect`](#cloacinactl-workflow-inspect), [`run`](#cloacinactl-workflow-run).

## cloacinactl workflow list

List all registered workflows.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-workflow-list--package"></a>`--package <PACKAGE>` | — | — | — |

## cloacinactl workflow inspect

Show tasks, deps, trigger rules, and schedules for a workflow.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-workflow-inspect-name"></a>`<NAME>` | — | — | Required. |

## cloacinactl workflow run

Kick off an execution.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-workflow-run-name"></a>`<NAME>` | — | — | Required. |
| <a id="cloacinactl-workflow-run--context"></a>`--context <CONTEXT>` | — | — | Context JSON file path, or `-` for stdin. |
| <a id="cloacinactl-workflow-run--priority"></a>`--priority <PRIORITY>` | — | — | The workflow priority of this run: 0 (the highest) to 10. The default is what the workflow declares, or 5. A priority above what your key may set is lowered to your limit, with a warning. |

## cloacinactl graph

Graph — computation graphs loaded in the server (health + pause state).

Commands: [`list`](#cloacinactl-graph-list), [`status`](#cloacinactl-graph-status), [`accumulators`](#cloacinactl-graph-accumulators).

## cloacinactl graph list

List loaded computation graphs with health + reactor pause state.

No flags of its own.

## cloacinactl graph status

Show a single graph's health, accumulators, and reactor pause state.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-graph-status-name"></a>`<NAME>` | — | — | Required. |

## cloacinactl graph accumulators

List accumulators across all loaded graphs with health.

No flags of its own.

## cloacinactl reactor

Reactor — list with health, and operator manual fire (force-fire / fire-with typed input).

Commands: [`list`](#cloacinactl-reactor-list), [`force-fire`](#cloacinactl-reactor-force-fire), [`fire`](#cloacinactl-reactor-fire).

## cloacinactl reactor list

List the reactors with their health, and the reason when a reactor cannot run.

No flags of its own.

## cloacinactl reactor force-fire

Force-fire a reactor with its CURRENT cache (no input injected).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-reactor-force-fire-name"></a>`<NAME>` | — | — | Reactor name.<br><br>Required. |

## cloacinactl reactor fire

Fire a reactor after replacing its cache with typed inputs.

Each `--input` is `source=<json>`; the JSON value is serialized to the boundary encoding server-side. Full-replace only (no partial merge).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-reactor-fire-name"></a>`<NAME>` | — | — | Reactor name.<br><br>Required. |
| <a id="cloacinactl-reactor-fire--input"></a>`--input <SOURCE=JSON>` | — | — | Per-source typed input as `source=<json>` (repeatable). Example: `--input prices='{"sym":"ABC","px":12.5}'`.<br><br>Required. |

## cloacinactl accumulator

Accumulator — operator manual event inject (typed JSON).

Commands: [`inject`](#cloacinactl-accumulator-inject).

## cloacinactl accumulator inject

Inject a single typed event into a running accumulator.

`--event <json>` is the payload; it's parsed as JSON, or treated as a JSON string if it isn't valid JSON (so `--event hello` works unquoted).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-accumulator-inject-name"></a>`<NAME>` | — | — | Accumulator name.<br><br>Required. |
| <a id="cloacinactl-accumulator-inject--event"></a>`--event <JSON>` | — | — | Event payload as JSON. Example: `--event '{"sym":"ABC","px":12.5}'`.<br><br>Required. |

## cloacinactl execution

Execution — runtime instances of a workflow.

Commands: [`list`](#cloacinactl-execution-list), [`status`](#cloacinactl-execution-status), [`cancel`](#cloacinactl-execution-cancel), [`events`](#cloacinactl-execution-events), [`output`](#cloacinactl-execution-output), [`context`](#cloacinactl-execution-context).

## cloacinactl execution list

Recent executions.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-execution-list--workflow"></a>`--workflow <WORKFLOW>` | — | — | — |
| <a id="cloacinactl-execution-list--status"></a>`--status <STATUS>` | — | — | — |
| <a id="cloacinactl-execution-list--limit"></a>`--limit <LIMIT>` | — | `50` | Maximum number of rows to return (server-side cap: 1000). |
| <a id="cloacinactl-execution-list--offset"></a>`--offset <OFFSET>` | — | `0` | Offset into the result set for pagination. |

## cloacinactl execution status

Current state of a single execution.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-execution-status-id"></a>`<ID>` | — | — | Required. |

## cloacinactl execution cancel

Cancel a run. Its waiting tasks never start; its tasks on agents are told to stop. A run that has ended is left as it is, and the answer says so (`cancelled: false`).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-execution-cancel-id"></a>`<ID>` | — | — | Required. |

## cloacinactl execution events

Event trail for an execution.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-execution-events-id"></a>`<ID>` | — | — | Required. |
| <a id="cloacinactl-execution-events--follow"></a>`--follow` | — | — | Follow live events over a WebSocket until Ctrl-C. |
| <a id="cloacinactl-execution-events--since"></a>`--since <SINCE>` | — | — | Only events since this duration ago (e.g. "5m"). |

## cloacinactl execution output

The end of what each attempt of a task wrote on stdout and stderr. Kept for tasks that ran in an agent's worker process. In the table format the text is printed as it is, under one header line per attempt.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-execution-output-id"></a>`<ID>` | — | — | The execution.<br><br>Required. |
| <a id="cloacinactl-execution-output-task"></a>`<TASK>` | — | — | The task execution id: the `id` of the task in the execution's task list.<br><br>Required. |
| <a id="cloacinactl-execution-output--attempt"></a>`--attempt <ATTEMPT>` | — | — | Only this attempt. |

## cloacinactl execution context

The context values of an execution, and the context that each task returned. The server redacts secret values and gives no values for a context over 1 MiB. The table format prints each context as JSON, under one header line.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-execution-context-id"></a>`<ID>` | — | — | The execution.<br><br>Required. |
| <a id="cloacinactl-execution-context--task"></a>`--task <TASK>` | — | — | Only the contexts of tasks whose name ends with this text. |

## cloacinactl audit

Audit — who did what, when, in which tenant (admin key).

Commands: [`list`](#cloacinactl-audit-list).

## cloacinactl audit list

Audit rows, newest first. Reads the tenant of the profile (tenant admin key); `--all-tenants` reads every tenant (platform admin key).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-audit-list--all-tenants"></a>`--all-tenants` | — | — | Read every tenant and platform actions (platform admin key). |
| <a id="cloacinactl-audit-list--action"></a>`--action <ACTION>` | — | — | Only rows with this action, for example `package.upload`. |
| <a id="cloacinactl-audit-list--actor"></a>`--actor <ACTOR>` | — | — | Only rows whose key id, key name or identity equals this. |
| <a id="cloacinactl-audit-list--since"></a>`--since <SINCE>` | — | — | Only rows at or after this RFC 3339 time. |
| <a id="cloacinactl-audit-list--until"></a>`--until <UNTIL>` | — | — | Only rows before this RFC 3339 time. |
| <a id="cloacinactl-audit-list--limit"></a>`--limit <LIMIT>` | — | `50` | Maximum number of rows (server-side cap: 200). |
| <a id="cloacinactl-audit-list--cursor"></a>`--cursor <CURSOR>` | — | — | Read rows older than this row id (the cursor of the page before). |

## cloacinactl tenant

Tenant — create/list/delete tenants (admin key).

Commands: [`create`](#cloacinactl-tenant-create), [`list`](#cloacinactl-tenant-list), [`delete`](#cloacinactl-tenant-delete), [`pool`](#cloacinactl-tenant-pool), [`settings`](#cloacinactl-tenant-settings), [`priority-limit`](#cloacinactl-tenant-priority-limit), [`package-source`](#cloacinactl-tenant-package-source).

## cloacinactl tenant create

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-create-name"></a>`<NAME>` | — | — | Required. |
| <a id="cloacinactl-tenant-create--description"></a>`--description <DESCRIPTION>` | — | — | Optional operator-facing description. |
| <a id="cloacinactl-tenant-create--password"></a>`--password <PASSWORD>` | — | — | Optional password. Auto-generated by the server when absent. |

## cloacinactl tenant list

No flags of its own.

## cloacinactl tenant delete

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-delete-name"></a>`<NAME>` | — | — | Required. |
| <a id="cloacinactl-tenant-delete--force"></a>`--force` | — | — | — |

## cloacinactl tenant pool

Agent pools of a tenant: the size, image, concurrency, cloud identity and network reach of its managed agents.

Commands: [`list`](#cloacinactl-tenant-pool-list), [`get`](#cloacinactl-tenant-pool-get), [`set`](#cloacinactl-tenant-pool-set), [`delete`](#cloacinactl-tenant-pool-delete).

## cloacinactl tenant pool list

List a tenant's agent pools. Every tenant has `default`.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-pool-list-tenant"></a>`<TENANT>` | — | — | Required. |

## cloacinactl tenant pool get

Show one agent pool.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-pool-get-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-pool-get-pool"></a>`<POOL>` | — | — | Required. |

## cloacinactl tenant pool set

Create a pool, or replace its settings with exactly what is given. A setting that is not given goes back to the server-wide default.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-pool-set-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-pool-set-pool"></a>`<POOL>` | — | — | Required. |
| <a id="cloacinactl-tenant-pool-set--file"></a>`--file <FILE>` | — | — | Read the settings from a JSON file (`-` for stdin) instead of the other flags. The object is the body of `PUT .../pools/<pool>`. |
| <a id="cloacinactl-tenant-pool-set--cpu-request"></a>`--cpu-request <CPU_REQUEST>` | — | — | CPU request of each agent, a Kubernetes quantity (`500m`). |
| <a id="cloacinactl-tenant-pool-set--memory-request"></a>`--memory-request <MEMORY_REQUEST>` | — | — | Memory request of each agent, a Kubernetes quantity (`8Gi`). |
| <a id="cloacinactl-tenant-pool-set--cpu-limit"></a>`--cpu-limit <CPU_LIMIT>` | — | — | CPU limit of each agent, a Kubernetes quantity (`4`). |
| <a id="cloacinactl-tenant-pool-set--memory-limit"></a>`--memory-limit <MEMORY_LIMIT>` | — | — | Memory limit of each agent, a Kubernetes quantity (`32Gi`). |
| <a id="cloacinactl-tenant-pool-set--max-concurrency"></a>`--max-concurrency <MAX_CONCURRENCY>` | — | — | How many tasks one agent runs at the same time. |
| <a id="cloacinactl-tenant-pool-set--warm-worker-idle-seconds"></a>`--warm-worker-idle-seconds <WARM_WORKER_IDLE_SECONDS>` | — | — | Seconds an idle warm worker stays alive on each agent, 1 to 86400. Not given: the agent's default, 60. |
| <a id="cloacinactl-tenant-pool-set--image"></a>`--image <IMAGE>` | — | — | Agent image. |
| <a id="cloacinactl-tenant-pool-set--service-account"></a>`--service-account <SERVICE_ACCOUNT>` | — | — | Kubernetes ServiceAccount the agents run as. |
| <a id="cloacinactl-tenant-pool-set--service-account-annotation"></a>`--service-account-annotation <KEY=VALUE>` | — | — | Annotation for that ServiceAccount, `KEY=VALUE`. Repeat for more. |
| <a id="cloacinactl-tenant-pool-set--pod-label"></a>`--pod-label <KEY=VALUE>` | — | — | Label for the pool's pods, `KEY=VALUE`. Repeat for more. |
| <a id="cloacinactl-tenant-pool-set--pod-annotation"></a>`--pod-annotation <KEY=VALUE>` | — | — | Annotation for the pool's pods, `KEY=VALUE`. Repeat for more. |
| <a id="cloacinactl-tenant-pool-set--automount-service-account-token"></a>`--automount-service-account-token <BOOL>` | — | — | The pods' `automountServiceAccountToken` (`true` or `false`). Not given: `false`, so the pods get no ServiceAccount token.<br><br>Values: `true`, `false`. |
| <a id="cloacinactl-tenant-pool-set--egress"></a>`--egress <CIDR[=PORTS]>` | — | — | Extra egress rule, `CIDR` or `CIDR=PORT[/PROTOCOL][,PORT...]` (`198.51.100.0/24=443,53/UDP`). Repeat for more. |
| <a id="cloacinactl-tenant-pool-set--agents"></a>`--agents <AGENTS>` | — | — | The most agents the pool runs (`max_agents`). Needed for a pool other than `default`; not for `default`. |
| <a id="cloacinactl-tenant-pool-set--min-agents"></a>`--min-agents <MIN_AGENTS>` | — | — | The fewest agents the pool runs (`min_agents`), at most `--agents`. The pool scales between the two on its waiting work; `0` lets it scale to zero. Not given: the pool keeps `--agents` agents. Not for `default`. |
| <a id="cloacinactl-tenant-pool-set--no-tenant-env"></a>`--no-tenant-env` | — | — | Leave the tenant's Secret `cloacina-tenant-env` out of the pool's pods (`tenant_env: false`). Not given: the pods get it. |
| <a id="cloacinactl-tenant-pool-set--secret-env"></a>`--secret-env <NAME>` | — | — | A Kubernetes Secret of the tenant namespace whose keys the pods get as environment variables. Repeat for more: in this order, after `cloacina-tenant-env`; on a key in two Secrets the later one wins. |
| <a id="cloacinactl-tenant-pool-set--secret-file"></a>`--secret-file <NAME[=PATH]>` | — | — | A Kubernetes Secret of the tenant namespace that the pods mount as files, read-only, mode 0440, at `PATH` below `/var/run/cloacina/secrets/`. Not given: `/var/run/cloacina/secrets/NAME`. Repeat for more. |

## cloacinactl tenant pool delete

Remove a pool (for `default`: clear its settings). The server refuses while the pool has agents: set `--agents 0` first.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-pool-delete-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-pool-delete-pool"></a>`<POOL>` | — | — | Required. |
| <a id="cloacinactl-tenant-pool-delete--force"></a>`--force` | — | — | — |

## cloacinactl tenant settings

The settings of a tenant. A tenant admin of the tenant, or a platform admin, reads and sets them.

Commands: [`get`](#cloacinactl-tenant-settings-get), [`set`](#cloacinactl-tenant-settings-set).

## cloacinactl tenant settings get

Show the settings of a tenant.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-settings-get-tenant"></a>`<TENANT>` | — | — | Required. |

## cloacinactl tenant settings set

Set the settings that are given; the others keep their value.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-settings-set-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-settings-set--refuse-dirty-packages"></a>`--refuse-dirty-packages <BOOL>` | — | — | Refuse an upload of a package packed from a working tree with changes that were not committed (`[metadata] source` with `dirty = true`): `400 dirty_package`. Default false.<br><br>Values: `true`, `false`. |

## cloacinactl tenant priority-limit

The priority limit of a tenant: the best priority that its work can have. A platform admin sets it. Each member of the tenant can read it.

Commands: [`get`](#cloacinactl-tenant-priority-limit-get), [`set`](#cloacinactl-tenant-priority-limit-set), [`clear`](#cloacinactl-tenant-priority-limit-clear).

## cloacinactl tenant priority-limit get

Show the priority limit of a tenant. 0 is no limit.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-priority-limit-get-tenant"></a>`<TENANT>` | — | — | Required. |

## cloacinactl tenant priority-limit set

Set the best priority that the work of a tenant can have. A run that asks for a better priority runs at the limit.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-priority-limit-set-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-priority-limit-set-limit"></a>`<LIMIT>` | — | — | The limit, from 0 (the best priority, no limit) to 10 (the worst).<br><br>Required. |

## cloacinactl tenant priority-limit clear

Remove the priority limit of a tenant.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-priority-limit-clear-tenant"></a>`<TENANT>` | — | — | Required. |

## cloacinactl tenant package-source

The package sources of a tenant: the private git hosts, cargo registries and Python index its builds fetch from (CLOACINA-T-1483). A tenant admin of the tenant, or a platform admin, sets them.

Commands: [`list`](#cloacinactl-tenant-package-source-list), [`set`](#cloacinactl-tenant-package-source-set), [`remove`](#cloacinactl-tenant-package-source-remove).

## cloacinactl tenant package-source list

List the package sources of a tenant. No credential shows.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-package-source-list-tenant"></a>`<TENANT>` | — | — | Required. |

## cloacinactl tenant package-source set

Set a package source, or replace it. Each credential comes from a file (`-` for stdin), never from the command line.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-package-source-set-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-package-source-set-name"></a>`<NAME>` | — | — | The name of the source. For a cargo registry, the registry name that `Cargo.toml` uses.<br><br>Required. |
| <a id="cloacinactl-tenant-package-source-set--kind"></a>`--kind <KIND>` | — | — | Required. Values: `git-https`, `git-ssh`, `cargo-registry`, `python-index`. |
| <a id="cloacinactl-tenant-package-source-set--host"></a>`--host <HOST>` | — | — | The host (`git.example.com`; for git over HTTPS a `:port` may follow). |
| <a id="cloacinactl-tenant-package-source-set--url"></a>`--url <URL>` | — | — | The index URL of a cargo registry or a Python index, with no user name or password in it. |
| <a id="cloacinactl-tenant-package-source-set--username"></a>`--username <USERNAME>` | — | — | The user name (git over HTTPS, Python index). |
| <a id="cloacinactl-tenant-package-source-set--token-file"></a>`--token-file <PATH>` | — | — | A file that holds the token (git over HTTPS, cargo registry). |
| <a id="cloacinactl-tenant-package-source-set--password-file"></a>`--password-file <PATH>` | — | — | A file that holds the password (Python index). |
| <a id="cloacinactl-tenant-package-source-set--private-key-file"></a>`--private-key-file <PATH>` | — | — | A file that holds the SSH private key (git over SSH). |
| <a id="cloacinactl-tenant-package-source-set--known-hosts-file"></a>`--known-hosts-file <PATH>` | — | — | A file that holds the `known_hosts` lines of the host (git over SSH). |

## cloacinactl tenant package-source remove

Remove a package source.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-tenant-package-source-remove-tenant"></a>`<TENANT>` | — | — | Required. |
| <a id="cloacinactl-tenant-package-source-remove-name"></a>`<NAME>` | — | — | Required. |
| <a id="cloacinactl-tenant-package-source-remove--force"></a>`--force` | — | — | — |

## cloacinactl tenants-file

Tenants file — the state of the server's tenants file (admin key).

Commands: [`status`](#cloacinactl-tenants-file-status).

## cloacinactl tenants-file status

The state of the tenants file: the last applied file, the errors, and each declared and undeclared tenant and pool (platform admin key).

No flags of its own.

## cloacinactl key

Key — API key lifecycle.

Commands: [`create`](#cloacinactl-key-create), [`set-priority`](#cloacinactl-key-set-priority), [`list`](#cloacinactl-key-list), [`revoke`](#cloacinactl-key-revoke).

## cloacinactl key create

Create an API key. With `--tenant <name>`, a key of that tenant (`POST /v1/tenants/{name}/keys`); without it, a key of `public` (`POST /v1/auth/keys`).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-key-create-name"></a>`<NAME>` | — | — | Human-readable name/label for the key.<br><br>Required. |
| <a id="cloacinactl-key-create--role"></a>`--role <ROLE>` | — | `read` | Values: `admin`, `write`, `read`, `agent`. |
| <a id="cloacinactl-key-create--platform-admin"></a>`--platform-admin` | — | — | Make a platform admin key: no tenant, role `admin` and the platform admin flag. Needs a platform admin key. |
| <a id="cloacinactl-key-create--expires-at"></a>`--expires-at <EXPIRES_AT>` | — | — | When the key expires: an RFC 3339 timestamp in the future, for example `2027-01-31T00:00:00Z`. Not set: the key does not expire. |
| <a id="cloacinactl-key-create--max-priority"></a>`--max-priority <MAX_PRIORITY>` | — | — | The highest priority the key may set, 0 (the highest) to 10. Not set: the default of its role. Not on a `read` or `agent` key. |

## cloacinactl key set-priority

Set the highest priority a key of the tenant may set (`PATCH /v1/tenants/{tenant}/keys/{id}`). Applies to the key's next request and to the next run of each package and schedule it set a priority for.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-key-set-priority-id"></a>`<ID>` | — | — | Required. |
| <a id="cloacinactl-key-set-priority--max-priority"></a>`--max-priority <MAX_PRIORITY>` | — | — | 0 (the highest) to 10. |
| <a id="cloacinactl-key-set-priority--clear"></a>`--clear` | — | — | Clear the key's own limit: the default of its role again. |

## cloacinactl key list

List API keys. With `--tenant <name>`, the keys of that tenant (`GET /v1/tenants/{name}/keys`); without it, every key (`GET /v1/auth/keys`, a platform admin route).

No flags of its own.

## cloacinactl key revoke

Revoke an API key. With `--tenant <name>`, a key of that tenant (`DELETE /v1/tenants/{name}/keys/{id}`); without it, `DELETE /v1/auth/keys/{id}`, a platform admin route.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-key-revoke-id"></a>`<ID>` | — | — | Required. |
| <a id="cloacinactl-key-revoke--force"></a>`--force` | — | — | — |

## cloacinactl secret

Secret — tenant secrets (encrypted; metadata-only reads).

Commands: [`create`](#cloacinactl-secret-create), [`rotate`](#cloacinactl-secret-rotate), [`list`](#cloacinactl-secret-list), [`get`](#cloacinactl-secret-get), [`delete`](#cloacinactl-secret-delete).

## cloacinactl secret create

Create a secret. Field VALUES come from a file (`k=@path`), stdin (`k=-`), or a prompt (`k` / `k=?`) — never an argv literal.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-secret-create-name"></a>`<NAME>` | — | — | Secret name (unique within the tenant).<br><br>Required. |
| <a id="cloacinactl-secret-create--field"></a>`--field <NAME=@path\|NAME=-\|NAME>`, `-f` | — | — | Repeatable field source: `NAME=@path` (file), `NAME=-` (stdin), or `NAME` / `NAME=?` (prompt). A literal `NAME=value` is rejected so a secret never lands on the command line.<br><br>Required. |

## cloacinactl secret rotate

Rotate a secret's values in place (the next fire sees the new value).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-secret-rotate-name"></a>`<NAME>` | — | — | Required. |
| <a id="cloacinactl-secret-rotate--field"></a>`--field <NAME=@path\|NAME=-\|NAME>`, `-f` | — | — | Required. |

## cloacinactl secret list

List secret metadata (names, field names, timestamps). Never shows values.

No flags of its own.

## cloacinactl secret get

Show one secret's metadata. Never shows values.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-secret-get-name"></a>`<NAME>` | — | — | Required. |

## cloacinactl secret delete

Delete a secret.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-secret-delete-name"></a>`<NAME>` | — | — | Required. |
| <a id="cloacinactl-secret-delete--force"></a>`--force` | — | — | — |

## cloacinactl trusted-key

Trusted key — the keys a tenant trusts for package signing.

Commands: [`add`](#cloacinactl-trusted-key-add), [`list`](#cloacinactl-trusted-key-list), [`revoke`](#cloacinactl-trusted-key-revoke).

## cloacinactl trusted-key add

Add an Ed25519 public key to the tenant's trusted keys.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trusted-key-add--pem-file"></a>`--pem-file <PATH>` | — | — | A PEM file with the public key (`-----BEGIN PUBLIC KEY-----`). |
| <a id="cloacinactl-trusted-key-add--public-key"></a>`--public-key <HEX>` | — | — | The raw 32-byte public key as 64 hexadecimal characters. |
| <a id="cloacinactl-trusted-key-add--name"></a>`--name <NAME>` | — | — | A name for the key, to tell the keys of the list apart. |

## cloacinactl trusted-key list

List the tenant's trusted keys. A revoked key stays in the list, marked.

No flags of its own.

## cloacinactl trusted-key revoke

Revoke a trusted key: no upload passes with it after.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trusted-key-revoke-id"></a>`<ID>` | — | — | The id of the key, from `add` or `list`.<br><br>Required. |
| <a id="cloacinactl-trusted-key-revoke--force"></a>`--force` | — | — | — |

## cloacinactl instance

Instance — named, param-bound workflow instances.

Commands: [`create`](#cloacinactl-instance-create), [`list`](#cloacinactl-instance-list), [`inspect`](#cloacinactl-instance-inspect), [`delete`](#cloacinactl-instance-delete).

## cloacinactl instance create

Create a named instance of a workflow.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-instance-create-workflow"></a>`<WORKFLOW>` | — | — | Workflow name.<br><br>Required. |
| <a id="cloacinactl-instance-create-instance"></a>`<INSTANCE>` | — | — | Instance name, unique per workflow.<br><br>Required. |
| <a id="cloacinactl-instance-create--param"></a>`--param <KEY=VALUE>` | — | — | Bind one parameter as `key=value`. Repeatable. The value is parsed as JSON when it parses (`count=5` binds the number 5) and taken as a string otherwise (`mode=copy`). |
| <a id="cloacinactl-instance-create--params"></a>`--params <FILE>` | — | — | Read all parameters from a JSON object file, or `-` for stdin. Merged UNDER `--param`, so an explicit flag wins on conflict. |
| <a id="cloacinactl-instance-create--cron"></a>`--cron <CRON>` | — | — | Cron expression. Omit to create an unscheduled binding that never fires on its own. |
| <a id="cloacinactl-instance-create--timezone"></a>`--timezone <TIMEZONE>` | — | — | IANA timezone for `--cron` (default: UTC). |
| <a id="cloacinactl-instance-create--catchup"></a>`--catchup <POLICY>` | — | — | What the schedule does with the fire times it missed: `skip` (default) or `run_all`. Needs `--cron`. |
| <a id="cloacinactl-instance-create--max-active-runs"></a>`--max-active-runs <N>` | — | — | The most runs of the schedule that may be active at once, 1 or more. At the limit no new run starts and the schedule stays due. Needs `--cron`. |
| <a id="cloacinactl-instance-create--priority"></a>`--priority <PRIORITY>` | — | — | The workflow priority of each fire, 0 (the highest) to 10. Each fire is held to your limit at the time of the fire. Not set: the priority the workflow declares. |
| <a id="cloacinactl-instance-create--disabled"></a>`--disabled` | — | — | Create the schedule disabled. |

## cloacinactl instance list

List a workflow's named instances.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-instance-list-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-instance-list--limit"></a>`--limit <LIMIT>` | — | `100` | — |
| <a id="cloacinactl-instance-list--offset"></a>`--offset <OFFSET>` | — | `0` | — |

## cloacinactl instance inspect

Show one instance.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-instance-inspect-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-instance-inspect-instance"></a>`<INSTANCE>` | — | — | Required. |

## cloacinactl instance delete

Delete an instance. In-flight executions are unaffected.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-instance-delete-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-instance-delete-instance"></a>`<INSTANCE>` | — | — | Required. |

## cloacinactl backfill

Backfill — load history: one run for each interval of a range.

Commands: [`create`](#cloacinactl-backfill-create), [`list`](#cloacinactl-backfill-list), [`inspect`](#cloacinactl-backfill-inspect), [`cancel`](#cloacinactl-backfill-cancel), [`retry`](#cloacinactl-backfill-retry).

## cloacinactl backfill create

Create a backfill: one run for each fire time from --start to --end.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-backfill-create-workflow"></a>`<WORKFLOW>` | — | — | Workflow name.<br><br>Required. |
| <a id="cloacinactl-backfill-create--start"></a>`--start <TIME>` | — | — | Start of the range, an RFC 3339 timestamp (`2026-01-01T00:00:00Z`). The backfill takes each fire time from the start to the end, both included. |
| <a id="cloacinactl-backfill-create--end"></a>`--end <TIME>` | — | — | End of the range, an RFC 3339 timestamp. |
| <a id="cloacinactl-backfill-create--interval"></a>`--interval <TIME>` | — | — | One interval only: its fire time (the end of the interval), an RFC 3339 timestamp. The same as --start and --end with this value. |
| <a id="cloacinactl-backfill-create--cron"></a>`--cron <CRON>` | — | — | Cron expression that gives the intervals. Omit it to use the cron schedule of the workflow, when it has exactly one. |
| <a id="cloacinactl-backfill-create--timezone"></a>`--timezone <TIMEZONE>` | — | — | IANA timezone for the cron expression (default: UTC, or the timezone of the workflow's schedule when --cron is omitted). |
| <a id="cloacinactl-backfill-create--max-active-runs"></a>`--max-active-runs <N>` | — | — | The most runs of the backfill that may be active at once (default: 1). |
| <a id="cloacinactl-backfill-create--param"></a>`--param <KEY=VALUE>` | — | — | Set one parameter of each run as `key=value`. Repeatable. The value is parsed as JSON when it parses and taken as a string otherwise. |
| <a id="cloacinactl-backfill-create--params"></a>`--params <FILE>` | — | — | Read all parameters from a JSON object file, or `-` for stdin. Merged under `--param`. |
| <a id="cloacinactl-backfill-create--priority"></a>`--priority <PRIORITY>` | — | — | The workflow priority of each run, 0 (the highest) to 10. Each run is held to your limit when it starts. Not set: the priority the workflow declares. |

## cloacinactl backfill list

List the backfills of a workflow, newest first, with their progress.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-backfill-list-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-backfill-list--limit"></a>`--limit <LIMIT>` | — | `100` | — |
| <a id="cloacinactl-backfill-list--offset"></a>`--offset <OFFSET>` | — | `0` | — |

## cloacinactl backfill inspect

Show one backfill: its progress and its failed intervals.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-backfill-inspect-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-backfill-inspect-id"></a>`<ID>` | — | — | Required. |

## cloacinactl backfill cancel

Stop a backfill. No new interval gets a run; active runs end on their own.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-backfill-cancel-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-backfill-cancel-id"></a>`<ID>` | — | — | Required. |

## cloacinactl backfill retry

Create a new backfill from the failed intervals of an earlier one.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-backfill-retry-workflow"></a>`<WORKFLOW>` | — | — | Required. |
| <a id="cloacinactl-backfill-retry-id"></a>`<ID>` | — | — | Id of the backfill whose failed intervals run again.<br><br>Required. |
| <a id="cloacinactl-backfill-retry--max-active-runs"></a>`--max-active-runs <N>` | — | — | The limit on active runs of the new backfill (default: the limit of the earlier one). |

## cloacinactl trigger

Trigger — registered event triggers.

Commands: [`list`](#cloacinactl-trigger-list), [`inspect`](#cloacinactl-trigger-inspect), [`pause`](#cloacinactl-trigger-pause), [`resume`](#cloacinactl-trigger-resume), [`fire`](#cloacinactl-trigger-fire).

## cloacinactl trigger list

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trigger-list--limit"></a>`--limit <LIMIT>` | — | `100` | Maximum number of rows to return (server-side cap: 1000). |
| <a id="cloacinactl-trigger-list--offset"></a>`--offset <OFFSET>` | — | `0` | Offset into the result set for pagination. |

## cloacinactl trigger inspect

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trigger-inspect-name"></a>`<NAME>` | — | — | Required. |

## cloacinactl trigger pause

Stop a trigger firing, without disabling or deleting it.

In-flight executions are unaffected — this only gates NEW ones. After the resume, the catch-up policy decides about the missed fires.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trigger-pause-name"></a>`<NAME>` | — | — | Trigger name, or the workflow name it fires.<br><br>Required. |

## cloacinactl trigger resume

Re-arm a paused trigger on its normal schedule.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trigger-resume-name"></a>`<NAME>` | — | — | Trigger name, or the workflow name it fires.<br><br>Required. |

## cloacinactl trigger fire

Fire a trigger by hand, fanning out to every subscribed workflow.

The started executions are marked `manual` so they are distinguishable from scheduled ones. The server does not start a paused workflow: `skipped_paused` names it. `not_started` names each other workflow that did not start, with the reason. A fire that starts no workflow is an error.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-trigger-fire-name"></a>`<NAME>` | — | — | Trigger name.<br><br>Required. |
| <a id="cloacinactl-trigger-fire--event"></a>`--event <JSON>` | — | — | Optional event payload merged into each fired workflow's context, as JSON. Validated against the trigger's declared pass-through schema when its subscribers declare one. |

## cloacinactl status

Composite status: daemon + server side by side.

No flags of its own.

## cloacinactl config

Manage configuration (get/set/list values in ~/.cloacina/config.toml).

Commands: [`get`](#cloacinactl-config-get), [`set`](#cloacinactl-config-set), [`list`](#cloacinactl-config-list), [`profile`](#cloacinactl-config-profile).

## cloacinactl config get

Get a configuration value.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-config-get-key"></a>`<KEY>` | — | — | Config key (e.g., "database_url", "daemon.poll_interval_ms").<br><br>Required. |

## cloacinactl config set

Set a configuration value.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-config-set-key"></a>`<KEY>` | — | — | Required. |
| <a id="cloacinactl-config-set-value"></a>`<VALUE>` | — | — | Required. |

## cloacinactl config list

List all configuration values.

No flags of its own.

## cloacinactl config profile

Manage server-targeting profiles.

Commands: [`set`](#cloacinactl-config-profile-set), [`list`](#cloacinactl-config-profile-list), [`use`](#cloacinactl-config-profile-use), [`delete`](#cloacinactl-config-profile-delete).

## cloacinactl config profile set

Upsert a profile by name. The global `--tenant` stores a tenant in the profile.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-config-profile-set-name"></a>`<NAME>` | — | — | Profile name.<br><br>Required. |
| <a id="cloacinactl-config-profile-set-server"></a>`<SERVER>` | — | — | Server URL.<br><br>Required. |
| <a id="cloacinactl-config-profile-set--api-key"></a>`--api-key <API_KEY>` | — | — | API key (raw, `env:VAR`, or `file:PATH`).<br><br>Required. |
| <a id="cloacinactl-config-profile-set--default"></a>`--default` | — | — | Also set this profile as the default. |

## cloacinactl config profile list

List profiles; default marked with `*`.

No flags of its own.

## cloacinactl config profile use

Set the default profile.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-config-profile-use-name"></a>`<NAME>` | — | — | Required. |

## cloacinactl config profile delete

Remove a profile; clears default_profile if it was the default.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-config-profile-delete-name"></a>`<NAME>` | — | — | Required. |

## cloacinactl admin

Administrative commands for managing the Cloacina system.

Commands: [`cleanup-events`](#cloacinactl-admin-cleanup-events).

## cloacinactl admin cleanup-events

Clean up old execution events from the database. With `--tenant`, the events of that tenant's schema.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-admin-cleanup-events--database-url"></a>`--database-url <DATABASE_URL>` | `DATABASE_URL` | — | — |
| <a id="cloacinactl-admin-cleanup-events--older-than"></a>`--older-than <OLDER_THAN>` | — | `90d` | — |
| <a id="cloacinactl-admin-cleanup-events--dry-run"></a>`--dry-run` | — | — | — |

## cloacinactl completions

Emit a shell completion script (bash, zsh, fish, powershell).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacinactl-completions-shell"></a>`<SHELL>` | — | — | Target shell.<br><br>Required. Values: `bash`, `elvish`, `fish`, `powershell`, `zsh`. |
