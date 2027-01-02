---
title: "Server Flags"
description: "Each flag of cloacina-server, generated from its command."
sidebar:
  order: 16
---

This page is generated from the command of `cloacina-server` (its `clap` definition). Do not edit it by hand. To write it again, run `angreal docs flags`. In CI, `angreal docs flags --check` fails when the page is different from the code.

Each flag has an anchor: the command path and the flag joined by `--`, for example `#cloacina-server--flag-name`. A default is the value that `--help` shows; `~` is the home folder of the user that runs the program.

The release gate compares these flags and their environment variables with the last release (see [the release gate](../../contributing/release-gate/)).

## cloacina-server

HTTP API server for Cloacina task orchestration engine.

Commands: [`emit-openapi`](#cloacina-server-emit-openapi), [`check-tenants-file`](#cloacina-server-check-tenants-file), [`builder-key`](#cloacina-server-builder-key).

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-server--verbose"></a>`--verbose`, `-v` | — | — | Enable verbose logging. |
| <a id="cloacina-server--home"></a>`--home <HOME>` | `CLOACINA_HOME` | `~/.cloacina` | Cloacina home directory. The images set it with `CLOACINA_HOME`; the flag wins over the variable. |
| <a id="cloacina-server--bind"></a>`--bind <BIND>` | — | `127.0.0.1:8080` | Address to bind the HTTP server to. |
| <a id="cloacina-server--metrics-bind"></a>`--metrics-bind <METRICS_BIND>` | `CLOACINA_METRICS_BIND` | — | Address of a separate listener for `/metrics` (for example `0.0.0.0:9090`). When set, `/metrics` is served only there and the main listener answers 404 for it. When not set, `/metrics` stays on `--bind` with no authentication. |
| <a id="cloacina-server--database-url"></a>`--database-url <DATABASE_URL>` | `DATABASE_URL` | — | PostgreSQL database URL (`postgres://` or `postgresql://`; overrides DATABASE_URL env var). The server does not run on SQLite: it refuses any other URL at start. Required to run the server; not needed for `emit-openapi`. |
| <a id="cloacina-server--bootstrap-key"></a>`--bootstrap-key <BOOTSTRAP_KEY>` | `CLOACINA_BOOTSTRAP_KEY` | — | Bootstrap API key (used instead of auto-generating on first startup). |
| <a id="cloacina-server--require-signatures"></a>`--require-signatures` | `CLOACINA_REQUIRE_SIGNATURES` | — | Require package signatures for workflow uploads. The signer must be a trusted key of the tenant, or of `--verification-org-id` if one is set. |
| <a id="cloacina-server--verification-org-id"></a>`--verification-org-id <VERIFICATION_ORG_ID>` | `CLOACINA_VERIFICATION_ORG_ID` | — | Server-wide trusted organization id (UUID). With `--require-signatures`, an upload is checked against the trusted keys of its tenant first, then against the keys of this organization: a key in it is trusted for every tenant. Optional: with none, each tenant trusts only its own keys. |
| <a id="cloacina-server--reconcile-interval-s"></a>`--reconcile-interval-s <RECONCILE_INTERVAL_S>` | — | — | Interval (seconds) between reconciler passes that sync the in-runner workflow registry with the DB. Default matches the cloacina runtime default; override upward for quiet prod, downward for fast e2e. |
| <a id="cloacina-server--tenant-runner-cache-size"></a>`--tenant-runner-cache-size <TENANT_RUNNER_CACHE_SIZE>` | `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | `256` | Warning limit on per-tenant `DefaultRunner` instances. Every tenant has a runner from server start until the tenant is deleted; none is stopped at this limit. Above it the server logs a warning. Default 256. |
| <a id="cloacina-server--tenant-deletion-drain-timeout-s"></a>`--tenant-deletion-drain-timeout-s <TENANT_DELETION_DRAIN_TIMEOUT_S>` | `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | `30` | Max seconds to wait for in-flight workflows to drain during tenant teardown. Past this, the runner is hard-evicted — any task that ignored cooperative cancellation will error on its next DB write once the schema is dropped in step 4. Default 30s. |
| <a id="cloacina-server--log-retention-days"></a>`--log-retention-days <LOG_RETENTION_DAYS>` | — | `14` | Number of daily-rotated log files to retain on disk. `0` disables pruning entirely (unbounded — explicit opt-out). Default 14 days. |
| <a id="cloacina-server--log-format"></a>`--log-format <LOG_FORMAT>` | `CLOACINA_LOG_FORMAT` | `text` | Format of the server's log lines on stderr: `text`, or `json` (one JSON object per line, for a log stack). The log file under `--home` is JSON in both. In `json`, a line written while a task runs in the server has the task's ids under `span`. |
| <a id="cloacina-server--task-log-url-template"></a>`--task-log-url-template <TASK_LOG_URL_TEMPLATE>` | `CLOACINA_TASK_LOG_URL_TEMPLATE` | — | Template of the URL of a task's logs in your log stack. The placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}` are filled in for each task, URL-encoded. The task API then gives `log_url`, and the UI shows a link. Not set = no link. |
| <a id="cloacina-server--run-history-retention-days"></a>`--run-history-retention-days <RUN_HISTORY_RETENTION_DAYS>` | `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | `0` | Days to keep a finished workflow run (status Completed, Failed or Cancelled) in the database, counted from when it finished. A background job then deletes the run with its task executions, task metadata, contexts, execution events, recovery events and schedule executions. Runs that are not finished are never deleted. `0` (the default) keeps run history for ever: an operator must set a period to turn the deletes on. Not related to `--log-retention-days`, which is about log files. |
| <a id="cloacina-server--outbox-acked-retention-s"></a>`--outbox-acked-retention-s <OUTBOX_ACKED_RETENTION_S>` | `CLOACINA_OUTBOX_ACKED_RETENTION_S` | `0` | Seconds to keep a `delivery_outbox` row after it was acked. A background job then deletes the row. `0` (the default) keeps acked rows for ever: an operator must set a period to turn the deletes on, and until then `delivery_outbox` grows with each delivered message. |
| <a id="cloacina-server--task-output-max-bytes"></a>`--task-output-max-bytes <TASK_OUTPUT_MAX_BYTES>` | `CLOACINA_TASK_OUTPUT_MAX_BYTES` | `262144` | Bytes of the end of each fleet task attempt's output (stdout and stderr, as one stream) that the agent keeps and the server stores with the result. Longer output is cut at its start and stored with a "cut" flag and its total size. `0` keeps no output. Default 262144 (256 KiB). |
| <a id="cloacina-server--task-output-retention-days"></a>`--task-output-retention-days <TASK_OUTPUT_RETENTION_DAYS>` | `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | `30` | Days to keep the stored output of a task attempt, counted from when it was stored. A background job then deletes it, whether `--run-history-retention-days` is set or not. `0` keeps it for ever. Default 30. |
| <a id="cloacina-server--retention-interval-s"></a>`--retention-interval-s <RETENTION_INTERVAL_S>` | `CLOACINA_RETENTION_INTERVAL_S` | `300` | Seconds between passes of the retention job. Default 300. |
| <a id="cloacina-server--default-executor"></a>`--default-executor <DEFAULT_EXECUTOR>` | `CLOACINA_DEFAULT_EXECUTOR` | — | Executor every task is dispatched to. Not set: `fleet` (the execution-agent fleet), or `default` (the in-process thread executor) with `--single-trust`. `default` needs `--single-trust`: the server does not start with it otherwise. The key must match a registered executor or the server fails fast at startup. `cloacinactl server start` forwards `[server].default_executor` of `config.toml` when it is set. |
| <a id="cloacina-server--single-trust"></a>`--single-trust` | `CLOACINA_SINGLE_TRUST` | — | Single trust: every tenant of this server is trusted as much as the server itself. Turns on the two things that run tenant code in the server process: packages are loaded in process (their libraries opened, their Python modules imported), and `--default-executor default` is allowed. Off by default: the server loads each package from the metadata document its compiler stored and sends every task to the agent fleet. The server logs a warning at start when it is on. |
| <a id="cloacina-server--agent-heartbeat-interval-s"></a>`--agent-heartbeat-interval-s <AGENT_HEARTBEAT_INTERVAL_S>` | `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | `15` | Heartbeat interval (seconds) the server advertises to fleet agents and uses as its liveness sweep cadence. Lower = faster dead-agent detection + in-flight reclaim, at the cost of more heartbeat traffic. Default 15. |
| <a id="cloacina-server--agent-liveness-misses"></a>`--agent-liveness-misses <AGENT_LIVENESS_MISSES>` | `CLOACINA_AGENT_LIVENESS_MISSES` | `3` | Consecutive missed heartbeats before the server marks a fleet agent dead and reclaims its in-flight work. Effective dead-after = interval × misses (default 15s × 3 = 45s). Lower = more aggressive failover, higher chance of evicting a briefly-slow agent. Default 3. |
| <a id="cloacina-server--fleet-task-timeout-s"></a>`--fleet-task-timeout-s <FLEET_TASK_TIMEOUT_S>` | `CLOACINA_FLEET_TASK_TIMEOUT_S` | `300` | Time limit (seconds) of a fleet task that sets none of its own. The agent stops waiting for the task after this long and the attempt fails as a timeout. A task sets its own limit with `#[task(timeout_seconds = N)]` or `@task(timeout_seconds=N)`. Default 300. |
| <a id="cloacina-server--fleet-task-timeout-max-s"></a>`--fleet-task-timeout-max-s <FLEET_TASK_TIMEOUT_MAX_S>` | `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | `86400` | Longest time limit (seconds) a fleet task can get. A task that asks for more gets this value, with a warning in the log. Must not be below `--fleet-task-timeout-s`. Default 86400 (24 hours). |
| <a id="cloacina-server--fleet-artifact-fetch-wait-s"></a>`--fleet-artifact-fetch-wait-s <FLEET_ARTIFACT_FETCH_WAIT_S>` | `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | `300` | How long (seconds) a fleet task waits, per attempt, while agents cannot fetch its package artifact. The time counts from the first refused fetch of the attempt; the task is dispatched again after a delay (2 s, growing to 30 s) and uses no retry attempt. After the limit the attempt fails with an error that names the artifact fetch. 0: the first failed fetch fails the attempt. Default 300. |
| <a id="cloacina-server--fleet-poll-timeout-s"></a>`--fleet-poll-timeout-s <FLEET_POLL_TIMEOUT_S>` | `CLOACINA_FLEET_POLL_TIMEOUT_S` | `30` | Time limit (seconds) of one poll of a poll trigger on an agent. The agent stops the poll after this long; the server waits this plus 10 s for the answer, then records the poll as missed and fires nothing. Default 30. |
| <a id="cloacina-server--priority-aging-interval-s"></a>`--priority-aging-interval-s <PRIORITY_AGING_INTERVAL_S>` | `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` | `120` | The ageing interval of waiting work, in whole seconds. For each interval a task has waited, its priority in the order of waiting work improves by one, never past 0. `0` switches ageing off. Default 120. |
| <a id="cloacina-server--context-warn-bytes"></a>`--context-warn-bytes <CONTEXT_WARN_BYTES>` | `CLOACINA_CONTEXT_WARN_BYTES` | `1048576` | Size in bytes above which the context a task returns, or the context built for a task, is logged as a warning and counted in `cloacina_context_size_warnings_total`. 0 turns the warning off. Default 1048576 (1 MiB). |
| <a id="cloacina-server--context-max-bytes"></a>`--context-max-bytes <CONTEXT_MAX_BYTES>` | `CLOACINA_CONTEXT_MAX_BYTES` | `16777216` | Largest size in bytes of a task context. A task whose result context or input context is larger fails with the size, the limit and the largest keys in the error, and is not retried. One setting for the whole server. 0 turns the limit off. Default 16777216 (16 MiB). |
| <a id="cloacina-server--reactor-value-max-bytes"></a>`--reactor-value-max-bytes <REACTOR_VALUE_MAX_BYTES>` | `CLOACINA_REACTOR_VALUE_MAX_BYTES` | `8192` | Largest size in bytes of one value into an accumulator, and of one value an accumulator gives its reactor. The four reactor limits apply to a reactor on an agent and to a reactor in this process (`--single-trust`). An injected event that is larger is refused with 413; a larger value from a stream source, and a larger value of an accumulator, is dropped, logged and counted. 0 turns the limit off. Default 8192 (8 KiB). |
| <a id="cloacina-server--reactor-checkpoint-warn-bytes"></a>`--reactor-checkpoint-warn-bytes <REACTOR_CHECKPOINT_WARN_BYTES>` | `CLOACINA_REACTOR_CHECKPOINT_WARN_BYTES` | `65536` | Size in bytes above which the checkpoint of a reactor (on an agent), or its state in the database (`--single-trust`), is logged and counted. The queue of a `sequential` reactor is not in the size. 0 turns the warning off. Default 65536 (64 KiB). |
| <a id="cloacina-server--reactor-checkpoint-max-bytes"></a>`--reactor-checkpoint-max-bytes <REACTOR_CHECKPOINT_MAX_BYTES>` | `CLOACINA_REACTOR_CHECKPOINT_MAX_BYTES` | `262144` | Largest size in bytes of the checkpoint of a reactor (on an agent), or of its state in the database (`--single-trust`). A larger one is not stored; the reactor runs on and shows as degraded. The queue of a `sequential` reactor is not in the size. 0 turns the limit off. Default 262144 (256 KiB). |
| <a id="cloacina-server--reactor-queue-max-bytes"></a>`--reactor-queue-max-bytes <REACTOR_QUEUE_MAX_BYTES>` | `CLOACINA_REACTOR_QUEUE_MAX_BYTES` | `1048576` | Largest size in bytes of the values in the queue of a `sequential` reactor. At this size the reactor takes no new value until the queue is shorter. 0 turns the cap off. Default 1048576 (1 MiB). |
| <a id="cloacina-server--cors-allowed-origins"></a>`--cors-allowed-origins <CORS_ALLOWED_ORIGINS>` | `CLOACINA_CORS_ALLOWED_ORIGINS` | — | CORS allowed origins, comma-separated (e.g. `https://ops.example.com,https://ui.example.com`, or `*` for any). CORS is DISABLED unless this is set — browser consumers require an explicit opt-in.<br><br>Takes a list separated by `,`. |
| <a id="cloacina-server--cors-allowed-methods"></a>`--cors-allowed-methods <CORS_ALLOWED_METHODS>` | `CLOACINA_CORS_ALLOWED_METHODS` | — | CORS allowed methods, comma-separated. Defaults to GET,POST,DELETE,OPTIONS when CORS is enabled.<br><br>Takes a list separated by `,`. |
| <a id="cloacina-server--cors-allowed-headers"></a>`--cors-allowed-headers <CORS_ALLOWED_HEADERS>` | `CLOACINA_CORS_ALLOWED_HEADERS` | — | CORS allowed request headers, comma-separated. Defaults to authorization,content-type when CORS is enabled.<br><br>Takes a list separated by `,`. |
| <a id="cloacina-server--alert-webhook-url"></a>`--alert-webhook-url <ALERT_WEBHOOK_URL>` | `CLOACINA_ALERT_WEBHOOK_URL` | — | Alert webhook: a URL that gets a JSON POST when a run ends. Not set = off. The URL can hold a token, so it is never logged. To sign each request, set `CLOACINA_ALERT_WEBHOOK_SECRET` (environment only): the header `X-Cloacina-Signature` then holds `t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<body>">`. |
| <a id="cloacina-server--alert-webhook-events"></a>`--alert-webhook-events <ALERT_WEBHOOK_EVENTS>` | `CLOACINA_ALERT_WEBHOOK_EVENTS` | — | Which run outcomes send an alert, comma-separated: `failed`, `completed`, `cancelled`, or `all`. Default `failed`.<br><br>Takes a list separated by `,`. |
| <a id="cloacina-server--alert-webhook-timeout-s"></a>`--alert-webhook-timeout-s <ALERT_WEBHOOK_TIMEOUT_S>` | `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | `10` | Seconds allowed for one alert webhook request. Default 10. |
| <a id="cloacina-server--alert-webhook-max-attempts"></a>`--alert-webhook-max-attempts <ALERT_WEBHOOK_MAX_ATTEMPTS>` | `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | `8` | The most sends of one alert before it is dropped. The wait between sends doubles from 30 seconds to 15 minutes. Default 8. |
| <a id="cloacina-server--public-base-url"></a>`--public-base-url <PUBLIC_BASE_URL>` | `CLOACINA_PUBLIC_BASE_URL` | — | The public URL of this server (for example `https://cloacina.example.com`). Used for the absolute links in an alert. Not set = the alert holds paths only. |
| <a id="cloacina-server--database-wait-timeout-s"></a>`--database-wait-timeout-s <DATABASE_WAIT_TIMEOUT_S>` | `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | `60` | Seconds to wait at start for the database to accept a connection. The server tries again with a growing delay (0.5 s, doubling, at most 5 s) and logs each wait. After this time it exits with an error. `0` means one try and no wait. The migrations run after the first connection. |
| <a id="cloacina-server--max-package-bytes"></a>`--max-package-bytes <MAX_PACKAGE_BYTES>` | `CLOACINA_MAX_PACKAGE_BYTES` | `104857600` | The largest package archive, in bytes, that an upload accepts. A larger upload is refused with status 413 and an error that names the size and this limit. Default: 104857600 (100 MiB). A Python package carries its vendored dependencies, one folder per platform. |
| <a id="cloacina-server--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive may unpack to. The server refuses an upload that unpacks to more, and so does its package loader. Default: 524288000 (500 MiB). The limits of 10,000 entries and of 10 times the archive size stay. |
| <a id="cloacina-server--agent-key-lifetime-days"></a>`--agent-key-lifetime-days <AGENT_KEY_LIFETIME_DAYS>` | `CLOACINA_AGENT_KEY_LIFETIME_DAYS` | `30` | Days an agent key that the Kubernetes actuator mints stays valid. After it the key is refused with 401 `key_expired`. Default 30. Docker actuator keys do not expire. |
| <a id="cloacina-server--agent-key-rotate-days"></a>`--agent-key-rotate-days <AGENT_KEY_ROTATE_DAYS>` | `CLOACINA_AGENT_KEY_ROTATE_DAYS` | `10` | Days left on an agent key at which the Kubernetes actuator replaces it: a new key in the Secret, and the pods roll onto it. The old key is revoked when every pool's rollout is complete. Must be at least 1 and less than `--agent-key-lifetime-days`. Default 10. |
| <a id="cloacina-server--extra-ca-bundle"></a>`--extra-ca-bundle <PATH>` | `CLOACINA_EXTRA_CA_BUNDLE` | — | A PEM file of CA certificates that the outbound HTTPS calls (`wasi:http`) of WASM plugins trust in addition to the public roots: for an internal service whose certificate a private CA signs. The file is read once at start; a file that is missing, empty or holds a certificate that is not valid stops the start. It grants no egress. The Kubernetes actuator gives it to the agents and compilers it starts. |
| <a id="cloacina-server--tenants-file"></a>`--tenants-file <PATH>` | `CLOACINA_TENANTS_FILE` | — | A tenants file (YAML, `kind: Tenants`) that declares tenants and their agent pools. The server applies it at start and each time its content changes; a change does not restart the server. A file that the server cannot read at start stops the start. A file that is not valid applies nothing: the last applied file stays in force, and `GET /v1/tenants-file` gives the errors. Not given: no tenants file. |
| <a id="cloacina-server--tenants-file-poll-s"></a>`--tenants-file-poll-s <TENANTS_FILE_POLL_S>` | `CLOACINA_TENANTS_FILE_POLL_S` | `30` | Seconds between two reads of the tenants file. The server compares the SHA-256 digest of the content, so it sees a Kubernetes ConfigMap update. At least 1. Default 30. |
| <a id="cloacina-server--ui-login-methods"></a>`--ui-login-methods <METHODS>` | `CLOACINA_UI_LOGIN_METHODS` | — | The sign-in tabs of the connect page of the UI, in order, separated by commas: `sso`, `password`, `key`. The page opens on the first tab. A method that is not in the list has no tab. The page does not show `sso` when the server has no OIDC sign-in. Not set: the tabs `password`, `key` and `sso`, and the page opens on `key`. This setting changes only the page: it does not turn off a sign-in route. |

## cloacina-server emit-openapi

Print the OpenAPI 3.1 document for the REST API to stdout and exit. No database or network access. The committed copy lives at `docs/public/openapi.json`; `angreal docs spec-check` diffs the two.

No flags of its own.

## cloacina-server check-tenants-file

Check a tenants file and exit: 0 when it is valid, 1 with every error when it is not. No database or cluster access: for the CI of the git repository that holds the file. The pool checks use the server-wide agent resources of `CLOACINA_AGENT_*`, as the server does.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-server-check-tenants-file-path"></a>`<PATH>` | — | — | The tenants file (YAML, `kind: Tenants`).<br><br>Required. |

## cloacina-server builder-key

List, change or revoke the builder keys of a tenant, and exit. The compiler signs the builds of the tenant with them. The command needs the database URL of the server.

Commands: [`list`](#cloacina-server-builder-key-list), [`rotate`](#cloacina-server-builder-key-rotate), [`revoke`](#cloacina-server-builder-key-revoke), [`export`](#cloacina-server-builder-key-export).

## cloacina-server builder-key list

Print each builder key of a tenant: the id, the kind, the state, the time and the fingerprint. It prints no private key.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-server-builder-key-list--tenant"></a>`--tenant <TENANT>` | — | — | The name of the tenant.<br><br>Required. |

## cloacina-server builder-key rotate

Make a new builder key for a tenant. The next build signs with it. The old key stays trusted, so the packages that have a build keep running. Needs the `CLOACINA_SECRET_KEK` of the server.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-server-builder-key-rotate--tenant"></a>`--tenant <TENANT>` | — | — | The name of the tenant.<br><br>Required. |

## cloacina-server builder-key revoke

Stop the trust in an old builder key or in the key of a compiler. The builds that it signed do not verify any more. The command refuses the current key: change that one first.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-server-builder-key-revoke--tenant"></a>`--tenant <TENANT>` | — | — | The name of the tenant.<br><br>Required. |
| <a id="cloacina-server-builder-key-revoke--key-id"></a>`--key-id <KEY_ID>` | — | — | The id of the key, from `builder-key list`.<br><br>Required. |

## cloacina-server builder-key export

Write the current builder key of a tenant to a file, for the `--builder-key-file` of a compiler that runs all the time. Only the user of the command can read the file. The command makes the key when the tenant has none. Without the `CLOACINA_SECRET_KEK` of the server, the tenant has no key, and the file is empty.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-server-builder-key-export--tenant"></a>`--tenant <TENANT>` | — | — | The name of the tenant.<br><br>Required. |
| <a id="cloacina-server-builder-key-export--output"></a>`--output <OUTPUT>` | — | — | The file. The command replaces it.<br><br>Required. |
| <a id="cloacina-server-builder-key-export--wait-s"></a>`--wait-s <WAIT_S>` | — | `0` | The seconds to try again, for a server that did not make its tables or the tenant yet. 0: one try. |

## Environment variables with no flag

The environment variable names in the server code (tests left out) that
no flag reads: a name read with `env::var`, or a `CLOACINA_*` string. Most
are settings the server reads; some are variables it sets on the agent and
compiler pods it starts.

- `CLOACINA_ADVERTISED_ADDRESS`
- `CLOACINA_AGENT_CPU`
- `CLOACINA_AGENT_CPU_LIMIT`
- `CLOACINA_AGENT_CPU_REQUEST`
- `CLOACINA_AGENT_DRAIN_SECONDS`
- `CLOACINA_AGENT_ID`
- `CLOACINA_AGENT_IMAGE`
- `CLOACINA_AGENT_LOG_FORMAT`
- `CLOACINA_AGENT_MAX_CONCURRENCY`
- `CLOACINA_AGENT_MEMORY`
- `CLOACINA_AGENT_MEMORY_LIMIT`
- `CLOACINA_AGENT_MEMORY_REQUEST`
- `CLOACINA_AGENT_NETWORK`
- `CLOACINA_AGENT_POOL`
- `CLOACINA_AGENT_SERVER_URL`
- `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS`
- `CLOACINA_ALERT_WEBHOOK_SECRET`
- `CLOACINA_API_KEY`
- `CLOACINA_AUTOSCALE`
- `CLOACINA_AUTOSCALE_COOLDOWN_S`
- `CLOACINA_AUTOSCALE_FLOOR`
- `CLOACINA_AUTOSCALE_IDLE_S`
- `CLOACINA_AUTOSCALE_INTERVAL_S`
- `CLOACINA_COMPILER_ALLOW_LOCAL_PATH`
- `CLOACINA_COMPILER_DEV_WORKSPACE`
- `CLOACINA_COMPILER_PYTHON_OFFLINE`
- `CLOACINA_COMPILER_PYTHON_PLATFORMS`
- `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR`
- `CLOACINA_COMPILER_PYTHON_VERSION`
- `CLOACINA_COMPILER_PYTHON_WHEEL_DIR`
- `CLOACINA_COMPILER_SCCACHE`
- `CLOACINA_COMPILER_VENDOR_DIR`
- `CLOACINA_DEFAULT_MAX_AGENTS`
- `CLOACINA_DEMO_TENANT_KEYS`
- `CLOACINA_FLEET_ACTUATOR`
- `CLOACINA_FLEET_DNS_NAMESPACE`
- `CLOACINA_FLEET_NAMESPACE_PREFIX`
- `CLOACINA_FLEET_NETWORK_POLICY`
- `CLOACINA_INITIAL_AGENTS`
- `CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S`
- `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD`
- `CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S`
- `CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD`
- `CLOACINA_OIDC_CLIENT_ID`
- `CLOACINA_OIDC_CLIENT_SECRET`
- `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S`
- `CLOACINA_OIDC_ISSUER`
- `CLOACINA_OIDC_MAP`
- `CLOACINA_OIDC_REDIRECT_URI`
- `CLOACINA_OIDC_SCOPES`
- `CLOACINA_OIDC_SESSION_MAX_AGE_S`
- `CLOACINA_OIDC_SUCCESS_REDIRECT`
- `CLOACINA_SERVER`
- `CLOACINA_SERVER_NAMESPACE`
- `CLOACINA_SERVER_POD_SELECTOR`
- `CLOACINA_SERVER_PORT`
- `CLOACINA_TENANT_COMPILERS`
- `CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH`
- `CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM`
- `CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S`
- `CLOACINA_TENANT_COMPILER_CACHE`
- `CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE`
- `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE`
- `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS`
- `CLOACINA_TENANT_COMPILER_CACHE_SIZE`
- `CLOACINA_TENANT_COMPILER_CARGO_FLAGS`
- `CLOACINA_TENANT_COMPILER_CPU_LIMIT`
- `CLOACINA_TENANT_COMPILER_CPU_REQUEST`
- `CLOACINA_TENANT_COMPILER_DATABASE_CIDRS`
- `CLOACINA_TENANT_COMPILER_DATABASE_URL`
- `CLOACINA_TENANT_COMPILER_DEV_WORKSPACE`
- `CLOACINA_TENANT_COMPILER_EGRESS`
- `CLOACINA_TENANT_COMPILER_EGRESS_CIDRS`
- `CLOACINA_TENANT_COMPILER_HARDENED`
- `CLOACINA_TENANT_COMPILER_HOME_SIZE`
- `CLOACINA_TENANT_COMPILER_IMAGE`
- `CLOACINA_TENANT_COMPILER_MAX_BUILDS`
- `CLOACINA_TENANT_COMPILER_MAX_BUILD_TIMEOUT_S`
- `CLOACINA_TENANT_COMPILER_MAX_CPU_LIMIT`
- `CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST`
- `CLOACINA_TENANT_COMPILER_MAX_MEMORY_LIMIT`
- `CLOACINA_TENANT_COMPILER_MAX_MEMORY_REQUEST`
- `CLOACINA_TENANT_COMPILER_MEMORY_LIMIT`
- `CLOACINA_TENANT_COMPILER_MEMORY_REQUEST`
- `CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE`
- `CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL`
- `CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE`
- `CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS`
- `CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR`
- `CLOACINA_TENANT_COMPILER_PYTHON_VERSION`
- `CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR`
- `CLOACINA_TENANT_COMPILER_SCCACHE_ACCESS_KEY_ID`
- `CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET`
- `CLOACINA_TENANT_COMPILER_SCCACHE_ENDPOINT`
- `CLOACINA_TENANT_COMPILER_SCCACHE_KEY_PREFIX`
- `CLOACINA_TENANT_COMPILER_SCCACHE_REGION`
- `CLOACINA_TENANT_COMPILER_SCCACHE_SECRET_ACCESS_KEY`
- `CLOACINA_TENANT_COMPILER_TARGET_DIR`
- `CLOACINA_TENANT_COMPILER_VENDOR_DIR`
- `CLOACINA_TRUST_PROXY_HEADERS`
- `DOCKER_HOST`
- `DOCKER_TLS_VERIFY`
- `KUBERNETES_SERVICE_HOST`
- `OTEL_EXPORTER_OTLP_ENDPOINT`
- `OTEL_SERVICE_NAME`
