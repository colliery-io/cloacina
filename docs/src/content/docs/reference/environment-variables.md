---
title: "Environment Variables"
description: "Reference for the environment variables that Cloacina reads"
sidebar:
  order: 25
---

This page lists the environment variables that the Cloacina programs read. The sections follow the program or the subsystem that reads each variable.

---

## Database

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `DATABASE_URL` | Database connection URL (PostgreSQL or SQLite) of the server, the compiler and the `admin` commands. The `--database-url` flag and the `database_url` key of `config.toml` also set it. | None | `postgresql://cloacina:cloacina@localhost:5432/cloacina` | Server, Compiler, Admin CLI | Yes (for `server start`, `compiler start` and the `admin` commands) |

### Resolution order

`cloacinactl server start`, `compiler start` and `admin cleanup-events` use the first of these that is set:

1. The `--database-url` flag.
2. The `DATABASE_URL` environment variable.
3. The `database_url` key in `~/.cloacina/config.toml`.

If none of them is set, the command stops with an error that names the three options. `cloacina-server` and `cloacina-compiler` read only the flag and the variable.

### Notes

- The scheme of the URL selects the backend: `postgresql://` or `postgres://` for PostgreSQL; `sqlite://`, a bare file path or `:memory:` for SQLite.
- The daemon does **not** read `DATABASE_URL`. It uses the SQLite database `~/.cloacina/cloacina.db`.
- Each tenant has its own PostgreSQL schema in the database of the URL.

---

## Server

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_BOOTSTRAP_KEY` | The API key that the server registers as the platform admin key at a start with no live platform admin key. If it is not set, the server makes a key. A value that the server used before is refused: remove or change it after the first start. | None (the server makes a key) | `sk-my-secret-bootstrap-key-abc123` | Server | No |
| `CLOACINA_REQUIRE_SIGNATURES` | When set, the server verifies the package signature at upload. The signer must be a trusted key of the tenant, or of the verification org of `CLOACINA_VERIFICATION_ORG_ID`. | `false` (off) | `true` | Server | No |
| `CLOACINA_VERIFICATION_ORG_ID` | The UUID of the verification org of the server (optional). The server accepts a key of the verification org for every tenant, after the keys of the tenant. With none, each tenant trusts only its own keys. | None | `12345678-1234-1234-1234-123456789abc` | Server | No |
| `CLOACINA_SECRET_KEK` | The key-encryption key (KEK) of the [tenant secrets](../../explanation/service/secrets/) store: base64 or hex of **exactly 32 bytes** (AES-256). It wraps the data key of each tenant. Keep it stable and keep a backup: without it, the server cannot read the secrets, and a new value makes them unreadable. When it is not set or not valid, the secret routes answer `503` and a task that asks for a secret fails. Make one with `openssl rand -base64 32` or `openssl rand -hex 32`. | None (secrets off) | the output of `openssl rand -base64 32` | Server | No |
| `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | Warning limit on the per-tenant `DefaultRunner` instances. Every tenant has a runner; the server stops none at the limit. Above it, the server logs a warning. | `256` | `1024` | Server | No |
| `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | The most seconds that a tenant delete waits for the running workflows of the tenant (step 2 of the 4 steps). After it, the server removes the runner. A task that ignores the cancel fails at its next database write. | `30` | `60` | Server | No |
| `CLOACINA_CORS_ALLOWED_ORIGINS` | Comma-separated origins that CORS allows. **CORS is off by default.** Set this to turn it on. `*` allows all origins. A browser app on a different origin, for example the web UI, needs it. | None (CORS off) | `https://ui.internal.example.com,https://app.example.com` | Server | No |
| `CLOACINA_CORS_ALLOWED_METHODS` | Comma-separated methods that CORS allows. Applies only when origins are set. | `GET,POST,DELETE,OPTIONS` | `GET,POST` | Server | No |
| `CLOACINA_CORS_ALLOWED_HEADERS` | Comma-separated request headers that CORS allows. Applies only when origins are set. | `authorization,content-type` | `authorization,content-type,x-tenant` | Server | No |
| `CLOACINA_ADVERTISED_ADDRESS` | The address of this server replica that it publishes when it claims a reactor. Another replica then sends the input of that reactor to this one. The Helm chart sets it when `reactorAffinity.enabled` is on. Not set: the replica publishes no address, and the input goes through the delivery outbox. | None | `http://198.51.100.7:8080` | Server | No |
| `CLOACINA_DEMO_TENANT_KEYS` | Demo stacks only. The server registers these API keys of tenants at start: `tenant:key[:role]`, separated by commas. | None | `acme:sk-demo:write` | Server | No |

### Local login throttle

The server locks a username, and a source address, after too many failed local logins.

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_LOGIN_THROTTLE_USER_THRESHOLD` | Failed logins in a row for one username before the server locks it. The lowest value is `1`. | `5` |
| `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD` | Failed logins in a row from one source address before the server locks it. `0` turns the address lock off. | `50` |
| `CLOACINA_LOGIN_THROTTLE_BASE_LOCK_S` | Seconds of the first lock of a username. Each further failure doubles it. | `30` |
| `CLOACINA_LOGIN_THROTTLE_MAX_LOCK_S` | The longest lock, in seconds. An address lock always has this length. A counter with no failure for this time goes back to zero. | `900` |
| `CLOACINA_TRUST_PROXY_HEADERS` | `1`, `true`, `TRUE` or `yes`: the server reads the source address from `X-Forwarded-For`. Set it only behind a proxy that writes that header itself. | off (the socket peer) |

Behind a reverse proxy, the socket peer is the proxy for every user. Set `CLOACINA_TRUST_PROXY_HEADERS`, or set `CLOACINA_LOGIN_THROTTLE_IP_THRESHOLD=0`.

### Server flags that also read a variable

These flags of `cloacina-server` also read an environment variable (the `env` attribute of `clap`). The flag wins over the variable. [Server Flags](../server-flags/) lists each flag with the default of the code.

| Variable | CLI Flag | Default | Description |
|----------|----------|---------|-------------|
| `DATABASE_URL` | `--database-url` | None | Database connection URL |
| `CLOACINA_HOME` | `--home` | `~/.cloacina` | Home directory for keys, logs and config. `cloacinactl` (global `--home`) and `cloacina-compiler` also read it. The images set it |
| `CLOACINA_BOOTSTRAP_KEY` | `--bootstrap-key` | None | Bootstrap platform admin key |
| `CLOACINA_METRICS_BIND` | `--metrics-bind` | None | Address of a separate listener for `/metrics`. When it is set, the main listener answers 404 for `/metrics` |
| `CLOACINA_REQUIRE_SIGNATURES` | `--require-signatures` | off | Verify the package signature at upload |
| `CLOACINA_ALERT_WEBHOOK_URL` | `--alert-webhook-url` | None | URL that gets a JSON `POST` when an execution ends. Not set: off. The server never logs it. See [Alert on a Failed Run](../../how-to/service/alert-on-a-failed-run/) |
| `CLOACINA_ALERT_WEBHOOK_EVENTS` | `--alert-webhook-events` | `failed` | Outcomes that send an alert, comma-separated: `failed`, `completed`, `cancelled`, or `all` |
| `CLOACINA_ALERT_WEBHOOK_SECRET` | — (environment only) | None | Shared secret that signs each alert request (`X-Cloacina-Signature`, HMAC-SHA256). The server never logs it |
| `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | `--alert-webhook-timeout-s` | `10` | Seconds allowed for one alert request |
| `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | `--alert-webhook-max-attempts` | `8` | The most sends of one alert. After the last one, the server drops the alert |
| `CLOACINA_PUBLIC_BASE_URL` | `--public-base-url` | None | Public URL of the server, for the absolute links in an alert |
| `CLOACINA_MAX_PACKAGE_BYTES` | `--max-package-bytes` | `104857600` | The largest package archive, in bytes, that an upload accepts (100 MiB). The server refuses a larger upload with status 413 and an error that names the size and the limit |
| `CLOACINA_MAX_UNPACKED_BYTES` | `--max-unpacked-bytes` | `524288000` | The largest size, in bytes, that a package archive can unpack to (500 MiB). The server refuses a larger archive at upload and at load. `cloacina-compiler`, `cloacina-agent`, `cloacinactl daemon` and `cloacinactl package validate`, `pack` and `publish` also read it: give each the same value |
| `CLOACINA_LOG_FORMAT` | `--log-format` | `text` | Format of the log lines of the server on stderr: `text` or `json` (one JSON object for each line). The log file under `--home` is JSON in both |
| `CLOACINA_TASK_LOG_URL_TEMPLATE` | `--task-log-url-template` | None | URL of the logs of a task in your log stack, with the placeholders `{tenant}`, `{execution_id}`, `{task}` and `{attempt}`. The task API gives it as `log_url`, and the web UI shows a link. Not set: no link. `cloacinactl server start` also takes it. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/) |
| `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | `--database-wait-timeout-s` | `60` | Seconds that the server waits at start for the database to accept a connection. It tries again with a growing delay (0.5 s, doubled each time, at most 5 s), then stops with an error. `0`: one try, no wait |
| `CLOACINA_VERIFICATION_ORG_ID` | `--verification-org-id` | None | UUID of the verification org of the server (optional) |
| `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | `--tenant-runner-cache-size` | `256` | Warning limit on the per-tenant runners |
| `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | `--tenant-deletion-drain-timeout-s` | `30` | Drain time of a tenant delete |
| `CLOACINA_SINGLE_TRUST` | `--single-trust` | off | The server trusts every tenant as much as itself. On: packages load in the server process (libraries opened, Python modules imported), the in-process executor is allowed, and the server logs a warning at start. Off: packages load from the metadata document that their compiler stored, and every task goes to the agents. See [Tenant code and the server process](../../explanation/service/security-model/#tenant-code-and-the-server-process). |
| `CLOACINA_DEFAULT_EXECUTOR` | `--default-executor` | `fleet`; `default` with single trust | The executor that gets every task. `fleet` sends it to the [execution-agent fleet](../../explanation/service/execution-agent-fleet/). `default` runs all work on the in-process thread executor and needs `CLOACINA_SINGLE_TRUST`, or the server does not start. An executor key that is not registered stops the start. `cloacinactl server start` forwards `[server].default_executor` of `config.toml`. |
| `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | `--agent-heartbeat-interval-s` | `15` | The heartbeat interval (seconds) that the server gives to the agents. The server also checks agent liveness at this interval. A lower value finds a dead agent sooner and gets its work back sooner, but sends more heartbeats. |
| `CLOACINA_AGENT_LIVENESS_MISSES` | `--agent-liveness-misses` | `3` | Missed heartbeats in a row before the server marks an agent dead and takes back its work. Dead after = interval × misses (default 15 s × 3 = 45 s). |
| `CLOACINA_AGENT_KEY_LIFETIME_DAYS` | `--agent-key-lifetime-days` | `30` | Days that an agent key from the Kubernetes actuator stays valid. After it, the server refuses the key with `401` `key_expired`. Agent keys of the Docker actuator do not expire. |
| `CLOACINA_AGENT_KEY_ROTATE_DAYS` | `--agent-key-rotate-days` | `10` | Days left on an agent key when the Kubernetes actuator replaces it: a new key in the Secret, and the pods roll onto it. The actuator revokes the old key when the rollout of every pool is complete. At least `1` and less than the lifetime, or the server does not start. |
| `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | `--run-history-retention-days` | `0` (off) | Days to keep a finished execution (Completed, Failed or Cancelled). After them, the retention task of the server deletes it with its task executions, task metadata, contexts, events, recovery events and schedule executions. `0` turns it off. The server never deletes an execution that is not finished. |
| `CLOACINA_OUTBOX_ACKED_RETENTION_S` | `--outbox-acked-retention-s` | `0` (off) | Seconds to keep a `delivery_outbox` row after its ack. `0` keeps acked rows for ever: `delivery_outbox` grows until you set a period. |
| `CLOACINA_RETENTION_INTERVAL_S` | `--retention-interval-s` | `300` | Seconds between passes of the retention task. |
| `CLOACINA_TASK_OUTPUT_MAX_BYTES` | `--task-output-max-bytes` | `262144` (256 KiB) | Bytes of the end of the output of each fleet task attempt (stdout and stderr, one stream) that the agent keeps and the server stores with the result. The agent cuts longer output at its start. `0` keeps none. See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/#the-end-of-the-output-of-a-task). |
| `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | `--task-output-retention-days` | `30` | Days to keep the stored output of a task attempt. The retention task deletes it after that, also when `CLOACINA_RUN_HISTORY_RETENTION_DAYS` is not set. `0` keeps it for ever. |
| `CLOACINA_FLEET_TASK_TIMEOUT_S` | `--fleet-task-timeout-s` | `300` | Time limit (seconds) of a fleet task that sets no limit (`#[task(timeout_seconds = N)]`, `@task(timeout_seconds=N)`). The agent applies it. The server waits for the result for that time plus 30 seconds. A graph firing that goes to an agent also gets this limit. |
| `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | `--fleet-task-timeout-max-s` | `86400` | The longest time limit (seconds) of a fleet task. A task that asks for more gets this value, with a warning in the log. A default above the maximum stops the server at start. |
| `CLOACINA_FLEET_GRAPH_FIRINGS` | `--fleet-graph-firings` | `inline` | Where an agent runs a graph firing: `inline` (in the agent process) or `worker` (in a worker process, with the limits, the time limit and the cancel of a task). Another value stops the server at start. |
| `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | `--fleet-artifact-fetch-wait-s` | `300` | How long (seconds) a fleet task waits, for each attempt, while the agents cannot fetch its package artifact. The time starts at the first refused fetch of the attempt. The server dispatches the task again after a delay of 2 s that grows to 30 s, and the task uses no retry attempt. After the limit, the attempt fails with an error that names the artifact fetch, and the retry policy of the task applies. `0`: the first failed fetch fails the attempt. |
| `CLOACINA_FLEET_POLL_TIMEOUT_S` | `--fleet-poll-timeout-s` | `30` | Time limit (seconds) of one poll of a poll trigger on an agent. The server waits this time plus 10 s for the answer. With no answer, it records the poll as missed in the `last_poll_error` of the trigger and fires nothing. `0` stops the server at start. |
| `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` | `--priority-aging-interval-s` | `120` | The ageing interval of waiting work, in whole seconds. For each interval that a task waits, its [priority](../../explanation/priority/) in the order of waiting work improves by one, never past 0. `0` turns ageing off. A value that is not a whole number stops the server at start. |
| `CLOACINA_CONTEXT_WARN_BYTES` | `--context-warn-bytes` | `1048576` (1 MiB) | Size in bytes above which the server logs a task context (the one that a task returns, or the one built for a task) as a warning with the task, the size and the largest keys, and counts it in `cloacina_context_size_warnings_total`. `0` turns the warning off. |
| `CLOACINA_CONTEXT_MAX_BYTES` | `--context-max-bytes` | `16777216` (16 MiB) | The largest size in bytes of a task context. A task whose result or input context is larger fails with the size, the limit and the largest keys in the error. The task gets no retry, and the context is not saved. One setting for the whole server. `0` turns the limit off. See [Context size limits](../../explanation/engine/context-management/#context-size-limits). |
| `CLOACINA_CORS_ALLOWED_ORIGINS` | `--cors-allowed-origins` | None (CORS off) | Comma-separated allowed origins. CORS is off until you set it. `*` allows all origins. |
| `CLOACINA_CORS_ALLOWED_METHODS` | `--cors-allowed-methods` | `GET,POST,DELETE,OPTIONS` | Comma-separated allowed methods. |
| `CLOACINA_CORS_ALLOWED_HEADERS` | `--cors-allowed-headers` | `authorization,content-type` | Comma-separated allowed request headers. |

`cloacinactl server start` takes each variable of this table in three ways: a flag of the same name, the variable, or a key of `[server]` in `config.toml`. See [Configuration](../configuration/#server-section). These are the exceptions:

- `DATABASE_URL`, `CLOACINA_BOOTSTRAP_KEY`, `CLOACINA_METRICS_BIND` and `CLOACINA_REQUIRE_SIGNATURES` are flags of `server start`, with no key in `[server]`.
- `server start` gives the alert webhook URL to the server as `CLOACINA_ALERT_WEBHOOK_URL`, not as an argument.
- `CLOACINA_ALERT_WEBHOOK_SECRET` is an environment variable only. The server that `server start` starts inherits it.

The Helm chart `cloacina-server` sets these variables from its values:

| Variable | Chart value | Chart default |
|----------|-------------|---------------|
| `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | `server.databaseWaitTimeoutSeconds` | `60` |
| `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | `retention.runHistoryDays` | `0` |
| `CLOACINA_OUTBOX_ACKED_RETENTION_S` | `retention.outboxAckedSeconds` | `0` |
| `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | `retention.taskOutputDays` | `30` |
| `CLOACINA_RETENTION_INTERVAL_S` | `retention.intervalSeconds` | `300` |
| `CLOACINA_TASK_OUTPUT_MAX_BYTES` | `taskOutput.maxBytes` | `262144` |
| `CLOACINA_FLEET_TASK_TIMEOUT_S` | `fleetTaskTimeLimits.defaultSeconds` | `300` |
| `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | `fleetTaskTimeLimits.maxSeconds` | `86400` |
| `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | `fleetTaskTimeLimits.artifactFetchWaitSeconds` | `300` |
| `CLOACINA_CONTEXT_WARN_BYTES` | `context.warnBytes` | `1048576` |
| `CLOACINA_CONTEXT_MAX_BYTES` | `context.maxBytes` | `16777216` |
| `CLOACINA_MAX_PACKAGE_BYTES` | `packages.maxPackageBytes` | `104857600` |
| `CLOACINA_MAX_UNPACKED_BYTES` | `packages.maxUnpackedBytes`; also set on the compiler of the chart | `524288000` |
| `CLOACINA_FLEET_GRAPH_FIRINGS` | `fleet.graphFirings` | `inline` |
| `CLOACINA_ALERT_WEBHOOK_URL` | `alertWebhook.url`, or `alertWebhook.urlSecretRef` (an existing Secret) | not set |
| `CLOACINA_ALERT_WEBHOOK_EVENTS` | `alertWebhook.events` | `[failed]` |
| `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | `alertWebhook.timeoutSeconds` | `10` |
| `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | `alertWebhook.maxAttempts` | `8` |
| `CLOACINA_PUBLIC_BASE_URL` | `alertWebhook.publicBaseUrl` | not set |
| `CLOACINA_ALERT_WEBHOOK_SECRET` | `alertWebhook.secretRef` (an existing Secret) | not set |

The chart writes the alert variables only when a URL is set.

The bind address (`--bind`, default `127.0.0.1:8080`), `--reconcile-interval-s` and `--log-retention-days` are flags only, with no environment variable. `cloacinactl server start` takes the last two as flags and as the `[server]` keys `reconcile_interval_s` and `log_retention_days`.

---

## Authentication (OIDC / SSO)

The server can send a login to an external OpenID Connect (OIDC) identity provider, for single sign-on (SSO). OIDC is off by default. If one of `CLOACINA_OIDC_ISSUER`, `CLOACINA_OIDC_CLIENT_ID` and `CLOACINA_OIDC_REDIRECT_URI` is not set, the server does not mount the OIDC login routes. Then only local accounts and API keys can log in.

The allowlist in `CLOACINA_OIDC_MAP` maps a valid OIDC identity to a Cloacina principal. The server **denies** an identity that matches no rule. See [Configure OIDC / SSO login](../../how-to/service/configure-oidc-sso/) for the full setup.

| Variable | Purpose | Default | Component | Required |
|----------|---------|---------|-----------|----------|
| `CLOACINA_OIDC_ISSUER` | OIDC issuer URL, for discovery and JWKS. With the client ID and the redirect URI, it mounts the OIDC login routes. | None (OIDC off) | Server | Conditional (all three of issuer, client ID and redirect URI turn OIDC on) |
| `CLOACINA_OIDC_CLIENT_ID` | The client ID registered at the identity provider. | None | Server | Conditional |
| `CLOACINA_OIDC_CLIENT_SECRET` | The client secret. Empty when the identity provider treats the client as public (PKCE). | Empty | Server | No |
| `CLOACINA_OIDC_REDIRECT_URI` | The callback URL that the identity provider sends the browser to after login. It must match the `/v1/auth/callback` route of the server, as registered at the identity provider. | None | Server | Conditional |
| `CLOACINA_OIDC_SCOPES` | Comma-separated scopes that the login asks for. | `openid,email,profile,groups` | Server | No |
| `CLOACINA_OIDC_MAP` | The allowlist of the platform admin that maps claims to `{tenant, role}`. Rules are separated by `;`: `<match>=<tenant>:<role>[:<max_priority>]`. `<match>` is `group:NAME`, `domain:NAME` or `sub:NAME`. `<tenant>` can be `_` for a global principal. The optional `<max_priority>` (0 to 10) is the highest priority that a matched login can set; a value outside 0 to 10 stops the start. A rule with another shape also stops the start, and the error quotes it. A `domain:` rule matches only an identity whose ID token has `email_verified: true`. The first rule that matches wins; the server denies an identity that matches none. Example: `group:acme-admins=acme:admin;domain:acme.com=acme:write`. The server reads it at start. Each refresh applies it to the claims stored at login, so a change applies after a rolling restart, and live sessions follow at their next refresh. | Empty (all identities denied) | Server | No (but empty = no OIDC access) |
| `CLOACINA_OIDC_SESSION_MAX_AGE_S` | The full lifetime of an OIDC login session, in seconds. After it, refresh fails and the user logs in again. | `28800` (8 hours) | Server | No |
| `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S` | How often, in seconds, a refresh reads the groups again at the identity provider, with the stored refresh token of the provider. Needs a refresh token from the provider and `CLOACINA_SECRET_KEK`. | `3600` (1 hour) | Server | No |
| `CLOACINA_OIDC_SUCCESS_REDIRECT` | When set, the browser login sends the browser here after a good login, and gives the memberships to the web app in the URL fragment. Not set: the callback returns the memberships as JSON. | None (JSON response) | Server | No |

---

## Agent

The [agent](../../explanation/service/execution-agent-fleet/) (`cloacina-agent`) has no database connection. It registers with a server, fetches compiled workflow artifacts, runs tasks and reports the results. Its settings name a server and an API key.

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_SERVER` | Base URL of the `cloacina-server` that the agent registers with (for REST and for the WebSocket ticket). Same as `--server`. | None | `http://cloacina-server:8080` | Agent | Yes |
| `CLOACINA_API_KEY` | The API key of the agent. Its tenant scope sets the tenants whose work the agent can get. The agent reads it once and removes it from its environment at start. The agent has no flag for the key: it refuses `--api-key`. | None | `sk-...` | Agent | Yes, or `CLOACINA_API_KEY_FILE` |
| `CLOACINA_API_KEY_FILE` | Path of a file that holds the API key of the agent. The agent ignores the whitespace around the key. Use it in place of `CLOACINA_API_KEY`; both together is an error. The agent does not delete the file. Same as `--api-key-file`. | None | `/run/secrets/cloacina/api-key` | Agent | No |
| `CLOACINA_AGENT_ID` | The ID of the agent, in place of one from the server. Same as `--agent-id`. The Kubernetes actuator sets it to the name of the pod, so the server can select the pod that stops when a pool scales down. | (from the server) | `cloacina-agent-7d9f8-x2k4p` | Agent | No |
| `CLOACINA_AGENT_CA_FILE` | PEM file of CA certificates that the agent trusts for an `https://` server, in addition to the system roots. A file that the agent cannot read, or that holds no certificate, stops the agent at start. Same as `--ca-file`. | None | `/etc/cloacina/ca/ca.crt` | Agent | No |
| `CLOACINA_AGENT_CACHE_DIR` | The folder where the agent keeps fetched workflow cdylibs by digest. A cache hit skips the REST fetch. Same as `--cache-dir`. | `<TMPDIR>/cloacina-agent-cache` | `/var/lib/cloacina-agent/cache` | Agent | No |
| `CLOACINA_MAX_UNPACKED_BYTES` | The largest size, in bytes, that a package or provider archive can unpack to. The agent does not load a larger one. Same as `--max-unpacked-bytes`. Use the value of the server. The actuator sets it to the value of the server when that is not the default. | `524288000` | `629145600` | Agent | No |
| `CLOACINA_AGENT_MAX_CONCURRENCY` | How many work packets the agent runs at the same time. Same as `--max-concurrency`. The actuator sets it from the `max_concurrency` setting of the pool. | `4` | `1` | Agent | No |
| `CLOACINA_AGENT_DRAIN_SECONDS` | On SIGTERM, how long the agent lets its running work finish. Then it gives the rest back to the server and stops. From the signal on, it takes no new work. Keep it below the termination grace period of the pod. Same as `--drain-seconds`. The Kubernetes actuator sets it from the same variable on the server. | `25` | `900` | Agent | No |
| `CLOACINA_AGENT_POOL` | The [agent pool](../../explanation/service/execution-agent-fleet/#agent-pools) of the agent, registered as the capability `pool:<name>`. Same as `--pool`. The actuator sets it for a pool other than `default`. Not set: the server counts the agent in `default`. | None | `big` | Agent | No |
| `CLOACINA_AGENT_CPU` | The total CPU that the agent offers to tasks, a Kubernetes quantity above zero. Same as `--cpu`. The agent reports it at registration, and the server places tasks against it by their CPU requests. The Kubernetes actuator sets it from the `cpu_limit` of the pool, or from its `cpu_request` when it sets no limit. The Docker actuator sets it from the CPU limit of the container. Not set: the agent reports none, and the server packs it by its slots only. | None | `4` | Agent | No |
| `CLOACINA_AGENT_MEMORY` | The total memory of the agent, a Kubernetes quantity above zero. Same as `--memory`. The agent reports it less `CLOACINA_AGENT_RESERVED_MEMORY`, and sets the memory limit of each task from it. The actuators set it like `CLOACINA_AGENT_CPU`, from the memory limit or request of the pool. | None | `32Gi` | Agent | No |
| `CLOACINA_AGENT_RESERVED_MEMORY` | The memory that the agent keeps for itself, a Kubernetes quantity or `0`. Same as `--reserved-memory`. The actuator does not set it. | `128Mi` | `256Mi` | Agent | No |
| `CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR` | The address-space ceiling of the worker process of a task, as a multiple of the memory limit of the task (plus 64 GiB). `0`: no ceiling. Same as `--task-address-space-factor`. The actuator does not set it. | `8` | `0` | Agent | No |
| `CLOACINA_AGENT_WARM_WORKERS` | The most idle [warm workers](../../explanation/service/execution-agent-fleet/#warm-workers) that the agent keeps. `0`: none. Same as `--warm-workers`. The actuator does not set it. | The value of `CLOACINA_AGENT_MAX_CONCURRENCY` | `0` | Agent | No |
| `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS` | Seconds that a warm worker can stay idle. Then the agent stops it. Same as `--warm-worker-idle-seconds`. The actuator does not set it. | `60` | `300` | Agent | No |
| `CLOACINA_AGENT_WARM_WORKER_MAX_JOBS` | The number of work packets after which the agent replaces a worker process with a new one that loaded its package in the background. Same as `--warm-worker-max-jobs`. The actuator does not set it. | `100` | `1000` | Agent | No |
| `CLOACINA_AGENT_WARM_WORKER_MAX_MEMORY_PERCENT` | The agent stops a worker that holds more than this share of the memory limit of its work after a work packet. Same as `--warm-worker-max-memory-percent`. The actuator does not set it. | `50` | `30` | Agent | No |
| `CLOACINA_AGENT_LOG_FORMAT` | Format of the log lines of the agent on stdout: `text` or `json` (one JSON object for each line). Same as `--log-format`. The actuator sets it to `json` on the agents that it starts when the `CLOACINA_AGENT_LOG_FORMAT` of the server is `json` (see [Actuator selection](#actuator-selection)). See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/). | `text` | `json` | Agent | No |
| `CLOACINA_AGENT_TASK_OUTPUT_MASKING` | Replace the exact values of the secrets of a task with `***` in its output: in the log of the agent and in the output kept with the result. Exact values only: see [What masking covers](../../how-to/service/find-a-tasks-logs/#what-masking-covers). Same as `--task-output-masking`. The actuator does not set it. | `true` | `false` | Agent | No |

The other agent options, `--capabilities` and `--target-triple-override`, are flags only. See the [CLI Reference](../cli/#agent).

---

## Fleet actuator & autoscaler

The server reads these variables. With them, the server can:

- Hold a limit on the agents of each tenant.
- Provision a pool of `cloacina-agent` workloads for each tenant, on a substrate (the *actuator*).
- Scale that pool from its waiting work (the *autoscaler*).

The actuator and the autoscaler run only when an actuator is selected. With `CLOACINA_FLEET_ACTUATOR=none` (the default), the server provisions no pool, and the control loop does not start. A provisioned pool does work only when the [default executor](../../explanation/service/execution-agent-fleet/) of the server is `fleet`.

:::caution
The server checks `CLOACINA_FLEET_ACTUATOR` against the host at start. With `docker`, the server does not start in Kubernetes (a service-account token mount or `KUBERNETES_SERVICE_HOST`). It also does not start with no Docker host (`DOCKER_HOST` or the Docker socket). `kubernetes` does not start when the server does not run in a cluster. A wrong actuator always stops the start.
:::

### Capacity limits and provisioning

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_DEFAULT_MAX_AGENTS` | The default limit on the agent count of a tenant, for the whole platform. The *effective limit* of a tenant is this value, unless an admin sets a limit for the tenant with `POST /v1/tenants/{id}/limits`. Provisioning and the autoscaler both stay within the effective limit. | `4` | `8` | Server | No |
| `CLOACINA_INITIAL_AGENTS` | The agents provisioned (as `desired_count`) when a tenant is created, at most `min(initial_agents, default_max_agents)`. `0` turns this off. If it fails, the server logs a warning, and the tenant create still succeeds. | `1` | `2` | Server | No |

### Actuator selection

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_FLEET_ACTUATOR` | The substrate on which the actuator reconciles the agent count of each tenant. `none`: actuation off. `docker`: for one user only (a laptop, one machine, development). It starts labelled `cloacina-agent` containers. The containers of all tenants share one Docker host and one network, with no namespaces, no network policies and no hardened pods, so it is not for several teams on one server. The server logs a warning at start when more than one tenant exists. `kubernetes`: scales a `cloacina-agent` Deployment for each tenant, in the namespace of the tenant. The server checks the value against the host at start. | `none` | `kubernetes` | Server | No |
| `CLOACINA_AGENT_IMAGE` | The agent image that the actuator runs for each tenant. | `cloacina-agent:latest` | `ghcr.io/colliery-io/cloacina-agent:latest` | Server (actuator) | No |
| `CLOACINA_AGENT_SERVER_URL` | The server URL that each agent gets as `CLOACINA_SERVER` (where the agent registers). | `http://server:8080` | `http://cloacina-server:8080` | Server (actuator) | No |
| `CLOACINA_AGENT_NETWORK` | **Docker actuator only.** The Docker network of each agent container, so that the agent can reach the server (for example the compose network). Not set: the network of the Docker daemon. The Kubernetes actuator ignores it. | None | `cloacina_net` | Server (Docker actuator) | No |
| `CLOACINA_AGENT_LOG_FORMAT` | Format of the log lines of the agents that the actuator starts: `text` or `json`. One value for every tenant and pool. For `json`, the actuator sets `CLOACINA_AGENT_LOG_FORMAT=json` on each agent that it starts. For `text`, it sets nothing, and the agent writes text. A value that is not `text` or `json` stops the server at start, with any actuator. The Kubernetes actuator applies a change at its next reconcile, which rolls the agent pods. The Docker actuator applies it to the containers that it starts after the change; a running container keeps its format. The chart sets it from `fleet.agentLogFormat`. The tenant compilers have no log format setting. | `text` | `json` | Server (actuator) | No |

#### Kubernetes agent pods

The **Kubernetes actuator** reads these variables and applies them to every `cloacina-agent` pod that it makes. They are the defaults of the server. The settings of an [agent pool](../../explanation/service/execution-agent-fleet/#agent-pools) replace the image and the four resource values for that pool. The chart sets them from `fleet.agentResources` and `fleet.networkPolicy` when `fleet.actuator=kubernetes`.

Agent pods run as non-root (uid and gid `10001`), with `readOnlyRootFilesystem`, no capabilities and `seccompProfile: RuntimeDefault`. They pass PodSecurity `restricted`. They have **no httpGet probes**: the agent is a WebSocket client with no health endpoint. The server tracks liveness through heartbeats (`CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` × `CLOACINA_AGENT_LIVENESS_MISSES`).

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_AGENT_CPU_REQUEST` | CPU request of each agent pod. | `250m` | `500m` | Server (Kubernetes actuator) | No |
| `CLOACINA_AGENT_MEMORY_REQUEST` | Memory request of each agent pod. | `256Mi` | `512Mi` | Server (Kubernetes actuator) | No |
| `CLOACINA_AGENT_CPU_LIMIT` | CPU limit of each agent pod. | `1` | `2` | Server (Kubernetes actuator) | No |
| `CLOACINA_AGENT_MEMORY_LIMIT` | Memory limit of each agent pod. The agent has a CPython interpreter (PyO3) and unpacks a `workflow/` and `vendor/` tree, so the default is large enough for Python workflows. | `1Gi` | `2Gi` | Server (Kubernetes actuator) | No |
| `CLOACINA_FLEET_NETWORK_POLICY` | Install a `NetworkPolicy` for the agents of each tenant: deny all ingress, allow egress to DNS and to the server only. `false`, `0`, `no` or `off` turn it off. It is a second layer only: the access checks of the server are the tenant boundary. | `true` | `false` | Server (Kubernetes actuator) | No |
| `CLOACINA_SERVER_NAMESPACE` | The namespace of `cloacina-server`. The egress rule of the NetworkPolicy allows this namespace. The policy needs it: with `CLOACINA_FLEET_NETWORK_POLICY` on, and this or `CLOACINA_SERVER_POD_SELECTOR` not set, the server does not start. The server also does not start when its RBAC lacks `create`, `patch` or `delete` on `networkpolicies`. | None | `cloacina-system` | Server (Kubernetes actuator) | With the policy on |
| `CLOACINA_SERVER_POD_SELECTOR` | The label selector of the server pods (`k=v,k=v`) that the egress rule of the NetworkPolicy allows. The chart sets the labels of the server pods, with `app.kubernetes.io/component=server`. The policy needs it (see above). | None | `app.kubernetes.io/name=cloacina-server,app.kubernetes.io/instance=rel,app.kubernetes.io/component=server` | Server (Kubernetes actuator) | With the policy on |
| `CLOACINA_SERVER_PORT` | The port of the server pods that the egress rule of the NetworkPolicy opens. | `8080` | `8080` | Server (Kubernetes actuator) | No |
| `CLOACINA_FLEET_DNS_NAMESPACE` | The namespace of the cluster DNS service. The NetworkPolicy allows UDP and TCP port 53 egress to it, so that agents can resolve the name of the server. | `kube-system` | `kube-system` | Server (Kubernetes actuator) | No |

The actuator makes a `read` API key for the tenant and gives it to the agents as `CLOACINA_API_KEY`. The agents then register like an agent that you start yourself (see [Agent](#agent)). The Docker actuator makes one key for each container. The Kubernetes actuator makes one key for each tenant in a `Secret`, and makes a new one at a scale-up.

#### A compiler for each tenant

The server reads these variables. With an actuator and `CLOACINA_TENANT_COMPILERS=true`, the server runs one `cloacina-compiler` for each tenant whose build queue has work. It stops the compiler when the queue has been empty for the cooldown. See [Run cloacina-compiler in Production](../../how-to/service/running-the-compiler/#how-many-compilers-a-deployment-runs).

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_TENANT_COMPILERS` | Run a compiler for each tenant. | `false` (the chart sets `true` with `fleet.actuator=kubernetes`) | `true` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_IMAGE` | The compiler image. | `cloacina-compiler:latest` | `ghcr.io/colliery-io/cloacina-compiler:0.12.0` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_DATABASE_URL` | Where the tenant compilers reach the database: host, port, database and parameters. The compilers do not use its user and password: each compiler connects as the build role of its tenant, `<tenant>$build`, with a password that the server sets at each start. | The URL of the server | `postgres://db.example:5432/cloacina` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_CARGO_FLAGS` | The full cargo flag list of a build, separated by spaces (the `--cargo-flags-replace` of the compiler). Empty keeps `build --release --lib --frozen --offline`. | empty | `build --lib` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_VENDOR_DIR` | `--vendor-dir`: a cargo home in the compiler image. | None | `/opt/vendor` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_DEV_WORKSPACE` | `--dev-workspace`: a Cloacina workspace in the image. Development only. | None | `/workspace` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_TARGET_DIR` | `--cargo-target-dir`. An absolute path. Used when the pod has no cache claim. With the claim, the target folder is `/var/cloacina/cache/target`. | `/workspace/target` | `/var/cache/target` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S` | `--build-timeout-s`. | None (the `600` of the compiler) | `1200` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_POLL_INTERVAL_MS` | `--poll-interval-ms`. | `1000` | `2000` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_COOLDOWN_S` | Seconds that the build queue of a tenant must be empty before the server stops its compiler. | `300` | `900` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_CPU_REQUEST` | CPU request of the compiler container. | `500m` | `1` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_MEMORY_REQUEST` | Memory request of the compiler container. | `1Gi` | `2Gi` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_CPU_LIMIT` | CPU limit of the compiler container. | `2` | `4` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_MEMORY_LIMIT` | Memory limit of the compiler container. | `4Gi` | `8Gi` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_CACHE_SIZE` | Size limit of each cache `emptyDir` (cargo home, target folder) when the pod has no cache claim. | `8Gi` | `20Gi` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_HARDENED` | Pod hardening: uid `10001`, read-only root filesystem, no capabilities, and writable paths on `emptyDir` volumes. `false` runs the image as it is built. | `true` | `false` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_EGRESS` | Crate egress in the NetworkPolicy of the compiler pods: `internet` (TCP 443 to public IPv4 addresses), `all`, or `none`. | `internet` | `none` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_EGRESS_CIDRS` | More egress CIDR blocks, separated by commas, on all ports. | None | `192.0.2.0/24` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_DATABASE_CIDRS` | CIDR blocks of the database, separated by commas. Empty allows the database port to all destinations. | None | `192.0.2.3/32` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM` | A PersistentVolumeClaim `cloacina-compiler-cache` for each tenant compiler, in the tenant namespace, for the cargo home, the target folder and the `uv` cache. The server makes it at the first start, keeps it across a scale to 0, and deletes it with the tenant. Hardened pods only. `false`: the caches are `emptyDir` volumes. | `true` | `false` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE` | Requested size of the claim, a storage quantity above zero. A claim that exists keeps its size. | `20Gi` | `50Gi` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS` | Storage class of the claim. Not set: no `storageClassName`, so the default class of the cluster. | None | `fast-ssd` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_HOME_SIZE` | Size limit of the home volume of a hardened compiler pod, where the build folder is. | `4Gi` | `8Gi` | Server (Kubernetes actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS` | The platforms for which the tenant compilers vendor Python dependencies, separated by commas. The compiler gets it as `CLOACINA_COMPILER_PYTHON_PLATFORMS`. A platform that the compiler does not know stops the server at start. | None (the `aarch64-linux`, `x86_64-linux` of the compiler) | `x86_64-linux` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_VERSION` | The Python version of the wheels, `major.minor`. The compiler gets it as `CLOACINA_COMPILER_PYTHON_VERSION`. | None (the `3.11` of the compiler) | `3.12` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL` | The package index of the tenant compilers. The Kubernetes actuator writes it into the Secret `cloacina-compiler-db` of the tenant namespace (key `python-index-url`), and the pod reads it as `CLOACINA_COMPILER_PYTHON_INDEX_URL`. It is never in the pod spec. The Docker actuator sets it in the environment of the container. | None (PyPI) | `https://pypi.internal.example.com/simple` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR` | A folder of wheels in the compiler image, an absolute path. The compiler gets it as `CLOACINA_COMPILER_PYTHON_WHEEL_DIR`. | None | `/opt/cloacina/wheels` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE` | No network for Python builds. The compiler gets it as `CLOACINA_COMPILER_PYTHON_OFFLINE`. With `CLOACINA_TENANT_COMPILER_HARDENED` on, it needs `CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR`, or the server does not start: the `uv` cache of the pod is empty at each start. | `false` | `true` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR` | The `uv` cache folder, an absolute path. The compiler gets it as `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR`. | None (hardened pod: `/var/cloacina/cache/uv` on the cache claim, or `/var/cloacina/uv-cache`, its own volume, with no claim) | `/var/cloacina/home/uv` | Server (actuator) | No |
| `CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE` | Size limit of the `uv` cache `emptyDir` of a hardened compiler pod with no cache claim. | `4Gi` | `10Gi` | Server (Kubernetes actuator) | No |

The Kubernetes actuator writes the NetworkPolicy of the compiler pods when `CLOACINA_FLEET_NETWORK_POLICY` is on, and uses `CLOACINA_FLEET_DNS_NAMESPACE`. The Docker actuator attaches a compiler container to `CLOACINA_AGENT_NETWORK`.

### Autoscaler

The autoscaler is one control loop. A Postgres advisory lock selects the one replica that runs it. At each tick, the loop does two steps:

1. It sets the agent count of each [agent pool](../../explanation/service/execution-agent-fleet/#how-a-pool-scales) of each tenant. The count comes from the waiting work that does not fit on the live agents of the pool. The loop packs the tasks by their CPU and memory requests. The count stays between the min and the max of the pool. A pool that is idle for `CLOACINA_AUTOSCALE_IDLE_S` goes back to its min.
2. It reconciles the actual count to the desired count through the actuator.

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_AUTOSCALE` | Turns off **only** the autoscale step. `0`, `false`, `off` or `no` freeze the counts, so that operators set them by hand (provision API, pool `min_agents`). The reconcile step continues. On by default when an actuator is active. | on (when the actuator is not `none`) | `false` | Server | No |
| `CLOACINA_AUTOSCALE_IDLE_S` | Seconds that a pool must be idle (no task running, none waiting) before it goes back to its min. | `300` | `900` | Server | No |
| `CLOACINA_AUTOSCALE_COOLDOWN_S` | The fewest seconds between two scale-downs of a pool. A scale-up does not wait. | `60` | `120` | Server | No |
| `CLOACINA_AUTOSCALE_FLOOR` | The min of the pool `default` of each tenant. A tenant with an active poll trigger keeps at least 1. | `0` | `1` | Server | No |
| `CLOACINA_AUTOSCALE_INTERVAL_S` | How often the control loop ticks (both steps). `0` or a value that is not a number gives the default. | `30` | `15` | Server | No |
| `CLOACINA_AGENT_DRAIN_SECONDS` | **Kubernetes actuator.** How long a managed agent drains on SIGTERM. Each agent gets it under the same name, and the `terminationGracePeriodSeconds` of the agent pods is this value plus 15. Not set: the default of the agent (25 s) and the default grace period of Kubernetes (30 s). A change rolls the agent pods once. | None | `900` | Server (Kubernetes actuator) | No |

See [Execution-Agent Fleet](../../explanation/service/execution-agent-fleet/) for the concepts, and the [Tenant agent fleet](../http-api/#tenant-agent-fleet) API for the limit and provision endpoints of each tenant.

---

## Registry variables (`CLOACINA_VAR_*`)

The variable registry gives configuration to workflows at runtime: external settings, secrets and connection strings. The name of each variable has this form:

```
CLOACINA_VAR_{NAME}
```

### Convention

```bash
export CLOACINA_VAR_KAFKA_BROKER=localhost:9092
export CLOACINA_VAR_ANALYTICS_DB=postgres://user:pass@host/db
export CLOACINA_VAR_API_KEY=abc123
export CLOACINA_VAR_MODEL_THRESHOLD=0.85
```

### Rust API

```rust
use cloacina::{var, var_or};

// Required variable: returns Err(VarNotFound) if it is not set
let broker = var("KAFKA_BROKER")?;

// Optional variable with a default
let threshold: f64 = var_or("MODEL_THRESHOLD", "0.5").parse().unwrap();
```

### Python API

```python
import cloaca

# Required variable: raises KeyError if it is not set
broker = cloaca.var("KAFKA_BROKER")

# Optional variable with a default
threshold = cloaca.var_or("MODEL_THRESHOLD", "0.5")
```

### Template resolution

The config values of a stream accumulator can refer to a variable with the `{{ NAME }}` syntax. When the accumulator starts, the loader replaces each reference with the value of `CLOACINA_VAR_<NAME>`:

```toml
[metadata.accumulators.config]
broker = "{{ KAFKA_BROKER }}"
topic = "{{ EVENTS_TOPIC }}"
```

If a variable is not set, the accumulator does not start. The log names the variables that are not set. The Rust function is `cloacina::var::resolve_template`.

### Common variable names

| Variable | Purpose | Example |
|----------|---------|---------|
| `CLOACINA_VAR_KAFKA_BROKER` | Kafka bootstrap server address | `localhost:9092` |
| `CLOACINA_VAR_ANALYTICS_DB` | Connection string of an analytics database | `postgres://user:pass@host/db` |
| `CLOACINA_VAR_API_KEY` | External API key for workflow tasks | `abc123` |
| `CLOACINA_VAR_MODEL_THRESHOLD` | Number setting of a model | `0.85` |

These are examples only. You can use any `CLOACINA_VAR_*` name that your workflows need.

---

## Constructor Providers

| Variable | Purpose | Default | Component | Required |
|----------|---------|---------|-----------|----------|
| `CLOACINA_PROVIDER_PATH` | The folder of unpacked provider packages for a `constructor!(from = "name[@version]")` reference. The order is: a path set in code for the whole process, then this variable, then the `providers` folder of the current working folder. The Rust engine, the graph loader and the Python bindings all read it. | `./providers` (in the current working folder) | Library, Computation Graph, Python | No |

See [Consume a provider](../../how-to/constructors/consume-a-provider/) for how to package and resolve providers.

---

## Observability

### Logging

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `RUST_LOG` | The tracing filter. It uses the `EnvFilter` syntax of `tracing-subscriber`. When it is not set, the filter is `info`. The `--verbose` flag sets `debug` in its place. The `trace` level writes task data to the log: on the server, the full outcome of each result that an agent reports (the output context of a success, the message of a failure); in every runner, the full error message of a failed task. At `info` and `warn`, an error message is cut to 300 characters. | `info` | `debug`, `cloacina=trace,tower_http=debug` | Server, Daemon, Admin CLI, Python runner | No |

The programs read `RUST_LOG` at start. The runner thread of the Python module reads it too, with `EnvFilter::from_default_env()`.

### OpenTelemetry (the `telemetry` feature)

`cloacina-server` exports OpenTelemetry traces when you build it with the `telemetry` Cargo feature. The export starts only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set.

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `OTEL_EXPORTER_OTLP_ENDPOINT` | The endpoint of the OTLP collector. When it is set, the server adds the OpenTelemetry tracing layer. The export uses gRPC (tonic). | None (export off) | `http://localhost:4317` | Server | No |
| `OTEL_SERVICE_NAME` | The service name in the traces. | `cloacina` | `cloacina-production` | Server | No |

When `OTEL_EXPORTER_OTLP_ENDPOINT` is **not** set, the server adds no OpenTelemetry layer.

### Prometheus metrics

The server and `cloacina-compiler` serve `/metrics` in the Prometheus format. No environment variable turns it on. By default, `/metrics` is on the main listener, with no authentication. To serve it only on a separate address, set `CLOACINA_METRICS_BIND` (server) or `CLOACINA_COMPILER_METRICS_BIND` (compiler). The [Metrics Catalog](../metrics-catalog/) lists each metric with its type, labels, meaning and example PromQL.

The main metrics for operators:

- `cloacina_workflows_total` (counter): executions.
- `cloacina_tasks_total` (counter): task attempts.
- `cloacina_api_requests_total` (counter): API requests.
- `cloacina_workflow_duration_seconds` (histogram).
- `cloacina_task_duration_seconds` (histogram).
- `cloacina_active_workflows` (gauge).
- `cloacina_active_tasks` (gauge).
- `cloacina_waiting_tasks` and `cloacina_oldest_waiting_task_age_seconds` (gauges): the tasks that wait for capacity, and the age of the oldest one.
- `cloacina_schedule_lag_seconds` (gauge): how late the most overdue cron schedule is.

The old `cloacina_pipeline*` names do not exist. The metrics use the `workflow*` names.

---

## Build and Development

### Cargo features

You select Cargo features with `--features` at build time. They are not environment variables. This table lists them because they change which environment variables a program reads.

| Feature | Crate | Description |
|---------|-------|-------------|
| `postgres` | `cloacina`, `cloacinactl`, `cloacina-server`, `cloacina-python` | The PostgreSQL backend (diesel, deadpool, tokio-postgres) |
| `sqlite` | `cloacina`, `cloacinactl`, `cloacina-server`, `cloacina-python` | The SQLite backend (bundled libsqlite3) |
| `macros` | `cloacina`, `cloacina-python` | The `#[workflow]` and `#[task]` macros |
| `auth` | `cloacina`, `cloacina-python` | API key authentication (needs `postgres`) |
| `telemetry` | `cloacina-server` | OpenTelemetry OTLP trace export |
| `embedded-ui` | `cloacina-server` | Serves the web UI from the server binary |
| `extension-module` | `cloacina-python` | The PyO3 extension module (maturin turns it on when it builds the `cloaca` wheel) |
| `constructor-packaging` | `cloacina` | Assemble, sign and pack provider archives. It does not need wasmtime |
| `constructors-wasm` | `cloacina` | The WASM constructor loader and executor bridge (adds wasmtime and cranelift, about 55 crates). It includes `constructor-packaging`. **Off by default** |

Default features of `cloacina`: `macros`, `postgres`, `sqlite`.

Default features of `cloacinactl`: `postgres`, `sqlite`.

Default features of `cloacina-server`: `postgres`.

There is **no `kafka` feature**. Event sources are constructor provider crates (for example `cloacina-provider-kafka`), not core Cargo features.

### Test configuration

| Variable | Purpose | Default | Example | Component | Required |
|----------|---------|---------|---------|-----------|----------|
| `CLOACINA_TEST_SCHEMA` | The PostgreSQL schema of the test fixture. When it is not set, the fixture makes a schema with a UUID name for each test session. Use it in CI to keep parallel runs apart. | A new schema (`test_{uuid}`) | `test_ci_job_42` | Integration tests | No |

The PostgreSQL fixture of the `cloacina` integration tests connects to `postgres://cloacina:cloacina@localhost:15432/cloacina`. It does not read `DATABASE_URL`.

---

## Python (PyO3 / Maturin)

Maturin builds the Python wheel (`cloaca`) with [PyO3](https://pyo3.rs/). See [maturin](https://github.com/PyO3/maturin).

### Build commands

```bash
# Development build (in place, for tests)
maturin develop --features "postgres,sqlite,macros,extension-module"

# Release wheel
maturin build --release --features "postgres,sqlite,macros,extension-module"
```

Maturin reads the usual Python and Rust build variables (`CC`, `RUSTFLAGS`, `PYO3_CROSS_*` and others). Cloacina adds no build-time variables of its own.

### Python runtime

For the variables that the `cloaca` module reads at runtime, see [Python Environment Variables](../python-environment-variables/).

---

## Docker Compose (Development)

The development compose file (`.angreal/docker-compose.yaml`) starts local services with these values:

### PostgreSQL

| Variable | Value | Description |
|----------|-------|-------------|
| `POSTGRES_USER` | `cloacina` | PostgreSQL superuser name |
| `POSTGRES_PASSWORD` | `cloacina` | PostgreSQL superuser password |
| `POSTGRES_DB` | `cloacina` | Default database name |

The host port is **15432** (port 5432 in the container), so that it does not collide with a local PostgreSQL. The test fixture uses this URL:

```
postgres://cloacina:cloacina@localhost:15432/cloacina
```

### Kafka

| Variable | Value | Description |
|----------|-------|-------------|
| `KAFKA_NODE_ID` | `1` | KRaft node ID |
| `KAFKA_PROCESS_ROLES` | `broker,controller` | Combined mode (no ZooKeeper) |
| `KAFKA_LISTENERS` | `PLAINTEXT://:9092,CONTROLLER://:9093` | Listener addresses |
| `KAFKA_ADVERTISED_LISTENERS` | `PLAINTEXT://localhost:9092` | Address given to clients |
| `CLUSTER_ID` | `cloacina-dev-cluster-001` | KRaft cluster ID |

Kafka listens on `localhost:9092`.

---

## Compiler

`cloacina-compiler` reads these variables. See [Compiler + Server Deployment Runbook](../../how-to/service/compiler-deployment-runbook/) for the flags of `cloacinactl compiler start`, and [Running the Compiler](../../how-to/service/running-the-compiler/) for the threat model and the flags that harden the compiler.

| Variable | Purpose | Default | Component | Notes |
|----------|---------|---------|-----------|-------|
| `CLOACINA_HOME` | The home folder of the compiler (logs and scratch space). | `~/.cloacina` | Compiler | Same as `--home`. The images set it. |
| `CLOACINA_COMPILER_METRICS_BIND` | Address of a separate listener for `/metrics`. When it is set, `--bind` answers 404 for `/metrics`. | None | Compiler | Same as `--metrics-bind`. |
| `CLOACINA_COMPILER_BUILD_TIMEOUT_S` | The longest time of one cargo build (seconds). | `600` | Compiler | Same as `--build-timeout-s`. After the limit, the compiler stops the build, and the stale-build sweeper takes the row back. |
| `CLOACINA_COMPILER_DESCRIBE_TIMEOUT_S` | The longest time of the describe step (seconds): the child process that reads the metadata of a built package. | `120` | Compiler | Same as `--describe-timeout-s`. After the limit, the compiler stops the child, and the build fails with that reason. |
| `CLOACINA_MAX_UNPACKED_BYTES` | The largest size, in bytes, that a package archive can unpack to. The compiler does not build a larger one. | `524288000` | Compiler | Same as `--max-unpacked-bytes`. Use the value of the server. |
| `CLOACINA_COMPILER_VENDOR_DIR` | `CARGO_HOME` of the cargo build: a vendored source tree that you prepare. | (the usual `~/.cargo` of cargo when it is not set) | Compiler | Same as `--vendor-dir`. With `--frozen --offline`, package builds use only what the operator allows. |
| `CLOACINA_COMPILER_BUILD_RLIMIT_CPU` | `RLIMIT_CPU` (CPU seconds) of the cargo build. | None | Compiler | Same as `--build-rlimit-cpu`. Linux only. |
| `CLOACINA_COMPILER_BUILD_RLIMIT_MEM` | `RLIMIT_AS` of the cargo build: bytes, or a size with `K`, `M` or `G`. | `4G` | Compiler | Same as `--build-rlimit-mem`. Linux only. |
| `CLOACINA_COMPILER_BUILD_RLIMIT_FILES` | `RLIMIT_NOFILE` (open files) of the cargo build. | `1024` | Compiler | Same as `--build-rlimit-files`. Linux only. |
| `CLOACINA_COMPILER_BUILD_RLIMIT_PROCS` | `RLIMIT_NPROC` (processes) of the cargo build. | `256` | Compiler | Same as `--build-rlimit-procs`. Linux only. |
| `CLOACINA_COMPILER_DEV_WORKSPACE` | **Development only.** Adds `[patch.crates-io]` entries that point to a local workspace, so that package builds use the local Cloacina crates in place of crates.io. Not for production. | (not set) | Compiler | Same as `--dev-workspace`. The demo compose file uses it. |
| `CLOACINA_COMPILER_PYTHON_PLATFORMS` | The platforms for which the compiler vendors the dependencies of a Python package, as a comma-separated list of `<arch>-<os>`. | `aarch64-linux,x86_64-linux` | Compiler | Same as `--python-platform` (repeatable). A package that the compiler vendored loads on these platforms only. |
| `CLOACINA_COMPILER_PYTHON_VERSION` | The Python version (`major.minor`) that the compiler vendors for. | `3.11` | Compiler | Same as `--python-version`. Use the Python of the servers and the agents. |
| `CLOACINA_COMPILER_PYTHON_INDEX_URL` | The package index of the wheels. | (PyPI) | Compiler | Same as `--python-index-url`. The compiler gives it to `uv` in the environment, not on the command line. Not used with `--python-offline` and a wheel folder. |
| `CLOACINA_COMPILER_PYTHON_WHEEL_DIR` | A folder of wheel files, for example one in the compiler image. It is one more place to find wheels, next to the index. With `CLOACINA_COMPILER_PYTHON_OFFLINE`, it is the only source. | (not set) | Compiler | Same as `--python-wheel-dir`. |
| `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR` | The cache folder of `uv`. | (the folder of `uv`, under the home folder) | Compiler | Same as `--python-uv-cache-dir`. The user of the compiler must be able to write to it. |
| `CLOACINA_COMPILER_PYTHON_OFFLINE` | `true`: vendor with no network. Every wheel must be in the wheel folder, or else in the `uv` cache. | `false` | Compiler | Same as `--python-offline`. Needs a wheel folder or a cache folder. |
| `CLOACINA_UV` | The `uv` program. | `uv` on `PATH` | Compiler, `cloacinactl package build`, `cloacinactl compiler start` | Same as `--uv` on the compiler. |

### Compiler tenant and target scope

These `cloacina-compiler` flags also read an environment variable (the `env` attribute of `clap`). They divide the build work between compiler processes.

| Variable | CLI Flag | Default | Description |
|----------|----------|---------|-------------|
| `CLOACINA_TENANT_SCHEMA` | `--tenant-schema` | None (public schema) | Limits this compiler to the Postgres schema of one tenant. When it is set, the compiler claims and builds **only** the pending packages of that tenant, with its own source, logs and target folder. Run one compiler for each tenant. |
| `CLOACINA_BUILD_TARGET` | `--build-target` | None (primary compiler) | Runs a **per-target** compiler that builds cdylibs for this triple (for example `x86_64-linux`). It fills `package_artifacts` for good packages that have no artifact for this architecture, and builds natively: run the container on that architecture. Leave it out for the primary compiler, which claims the pending rows. |
| `CLOACINA_BUILD_TARGET_PACKAGE` | `--build-target-package` | None | Limits the per-target scan to one package name. Applies only with `CLOACINA_BUILD_TARGET`. |

`cloacina-compiler` reads the database URL from `--database-url` or `DATABASE_URL` only.

## Install script (`scripts/install.sh`)

| Variable | Purpose | Default |
|----------|---------|---------|
| `CLOACINA_REPO` | The GitHub repository to install from (for example a fork). | `colliery-io/cloacina` |

The version and the install folder are flags, not environment variables: `--version vX.Y.Z` and `--prefix DIR`. The binary goes into `DIR/bin`; the default prefix is `$HOME/.cloacina`. The script installs `cloacinactl` only.

## Summary table

All Cloacina environment variables in one table:

| Variable | Component | Purpose |
|----------|-----------|---------|
| `DATABASE_URL` | Server, Compiler, Admin | Database connection URL (PostgreSQL or SQLite) |
| `CLOACINA_HOME` | Server, Compiler, `cloacinactl` | Home folder (default `~/.cloacina`) |
| `CLOACINA_BOOTSTRAP_KEY` | Server | First-run platform admin key |
| `CLOACINA_REQUIRE_SIGNATURES` | Server | Turn on package signature checks |
| `CLOACINA_VERIFICATION_ORG_ID` | Server | UUID of the verification org of the server (optional) |
| `CLOACINA_SECRET_KEK` | Server | Key-encryption key of the tenant secrets |
| `CLOACINA_METRICS_BIND` | Server | Separate listener for `/metrics` |
| `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | Server | Warning limit on per-tenant runners |
| `CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S` | Server | Drain time of a tenant delete |
| `CLOACINA_DATABASE_WAIT_TIMEOUT_S` | Server | Wait for the database at start |
| `CLOACINA_MAX_PACKAGE_BYTES` | Server | Largest package upload, in bytes (default `104857600`) |
| `CLOACINA_MAX_UNPACKED_BYTES` | Server, Compiler, Agent, Daemon, `cloacinactl` | Largest unpacked size of a package archive, in bytes (default `524288000`) |
| `CLOACINA_UV` | Compiler, `cloacinactl` | Path of the `uv` program (default: `uv` on `PATH`) |
| `CLOACINA_DEFAULT_EXECUTOR` | Server | Executor key that gets every task (default `fleet`; `default` needs single trust) |
| `CLOACINA_SINGLE_TRUST` | Server | Single trust: tenant code runs in the server process (default off) |
| `CLOACINA_AGENT_HEARTBEAT_INTERVAL_S` | Server | Heartbeat interval of the agents and of the liveness check |
| `CLOACINA_AGENT_LIVENESS_MISSES` | Server | Missed heartbeats before an agent is dead |
| `CLOACINA_AGENT_KEY_LIFETIME_DAYS` | Server | Lifetime of a Kubernetes agent key (default `30`) |
| `CLOACINA_AGENT_KEY_ROTATE_DAYS` | Server | Days left when a Kubernetes agent key is replaced (default `10`) |
| `CLOACINA_FLEET_TASK_TIMEOUT_S` | Server | Time limit of a fleet task that sets none (default `300`) |
| `CLOACINA_FLEET_TASK_TIMEOUT_MAX_S` | Server | Longest time limit of a fleet task (default `86400`) |
| `CLOACINA_FLEET_GRAPH_FIRINGS` | Server | Where agents run graph firings: `inline` or `worker` (default `inline`) |
| `CLOACINA_FLEET_ARTIFACT_FETCH_WAIT_S` | Server | How long a fleet task waits, for each attempt, while agents cannot fetch its package artifact (default `300`) |
| `CLOACINA_FLEET_POLL_TIMEOUT_S` | Server | Time limit of one poll of a poll trigger on an agent (default `30`) |
| `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` | Server | Ageing interval of waiting work (default `120`; `0` = off) |
| `CLOACINA_CONTEXT_WARN_BYTES` | Server | Size above which the server logs and counts a task context (default `1048576`; `0` = off) |
| `CLOACINA_CONTEXT_MAX_BYTES` | Server | Largest size of a task context; a larger one fails its task (default `16777216`; `0` = off) |
| `CLOACINA_TASK_OUTPUT_MAX_BYTES` | Server | Bytes of the end of the output of each fleet task attempt that are kept (default `262144`; `0` = none) |
| `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | Server | Days to keep the stored output of a task attempt (default `30`; `0` = for ever) |
| `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | Server | Days to keep a finished execution (default `0` = for ever) |
| `CLOACINA_OUTBOX_ACKED_RETENTION_S` | Server | Seconds to keep an acked outbox row (default `0` = for ever) |
| `CLOACINA_RETENTION_INTERVAL_S` | Server | Interval of the retention task (default `300`) |
| `CLOACINA_CORS_ALLOWED_ORIGINS` / `_METHODS` / `_HEADERS` | Server | CORS settings (CORS off until origins are set) |
| `CLOACINA_ALERT_WEBHOOK_URL` / `_EVENTS` / `_SECRET` / `_TIMEOUT_S` / `_MAX_ATTEMPTS` | Server | Alert webhook |
| `CLOACINA_PUBLIC_BASE_URL` | Server | Public URL for the links in an alert |
| `CLOACINA_LOG_FORMAT` | Server | Format of the log lines of the server on stderr: `text` (default) or `json` |
| `CLOACINA_TASK_LOG_URL_TEMPLATE` | Server | URL template of the logs of a task; not set = no link in the UI |
| `CLOACINA_LOGIN_THROTTLE_*` | Server | Lock after failed local logins |
| `CLOACINA_TRUST_PROXY_HEADERS` | Server | Read the source address from `X-Forwarded-For` |
| `CLOACINA_ADVERTISED_ADDRESS` | Server | Address that a replica publishes for its reactors |
| `CLOACINA_DEFAULT_MAX_AGENTS` | Server | Default agent limit of each tenant (default `4`) |
| `CLOACINA_INITIAL_AGENTS` | Server | Agents provisioned when a tenant is created (default `1`; `0` turns it off) |
| `CLOACINA_FLEET_ACTUATOR` | Server | Actuator substrate: `none`, `docker` (one user only) or `kubernetes` (default `none`) |
| `CLOACINA_AGENT_IMAGE` | Server (actuator) | Agent image that the actuator runs for each tenant |
| `CLOACINA_AGENT_SERVER_URL` | Server (actuator) | Server URL that the agents get as `CLOACINA_SERVER` |
| `CLOACINA_AGENT_NETWORK` | Server (Docker actuator) | Docker network of the agent containers |
| `CLOACINA_AGENT_CPU_REQUEST` / `_MEMORY_REQUEST` / `_CPU_LIMIT` / `_MEMORY_LIMIT` | Server (Kubernetes actuator) | Resource requests and limits of the agent pods (defaults `250m`, `256Mi`, `1`, `1Gi`) |
| `CLOACINA_FLEET_NETWORK_POLICY` | Server (Kubernetes actuator) | Install the NetworkPolicy of the agents of each tenant (default `true`) |
| `CLOACINA_TENANT_COMPILERS` | Server (actuator) | Run one compiler for each tenant, scaled with its build queue (default `false`); the settings are `CLOACINA_TENANT_COMPILER_*` |
| `CLOACINA_SERVER_NAMESPACE` | Server (Kubernetes actuator) | Server namespace for the egress rule of the NetworkPolicy |
| `CLOACINA_SERVER_POD_SELECTOR` | Server (Kubernetes actuator) | Server pod selector (`k=v,k=v`) for the egress rule of the NetworkPolicy |
| `CLOACINA_SERVER_PORT` | Server (Kubernetes actuator) | Server pod port that the egress rule opens (default `8080`) |
| `CLOACINA_FLEET_DNS_NAMESPACE` | Server (Kubernetes actuator) | DNS namespace for port 53 egress (default `kube-system`) |
| `CLOACINA_AUTOSCALE` | Server | Turns off the autoscale step (default on when an actuator is active) |
| `CLOACINA_AUTOSCALE_IDLE_S` | Server | Seconds that a pool must be idle before it goes back to its min (default `300`) |
| `CLOACINA_AUTOSCALE_COOLDOWN_S` | Server | Fewest seconds between two scale-downs of a pool (default `60`) |
| `CLOACINA_AUTOSCALE_FLOOR` | Server | The min of the pool `default` of each tenant (default `0`) |
| `CLOACINA_AUTOSCALE_INTERVAL_S` | Server | Tick interval of the control loop (default `30`) |
| `CLOACINA_AGENT_DRAIN_SECONDS` | Server (Kubernetes actuator) | Drain time of managed agents on SIGTERM; each agent gets it under the same name; sets the grace period of the pods (not set: agent default 25 s) |
| `CLOACINA_SERVER` | Agent | Base URL of the server that the agent registers with |
| `CLOACINA_API_KEY` | Agent | API key of the agent (tenant scope) |
| `CLOACINA_API_KEY_FILE` | Agent | File that holds the API key of the agent |
| `CLOACINA_AGENT_ID` | Agent | ID of the agent (not set: from the server) |
| `CLOACINA_AGENT_CA_FILE` | Agent | More CA certificates for an `https://` server |
| `CLOACINA_AGENT_CACHE_DIR` | Agent | Cache folder of fetched cdylibs |
| `CLOACINA_AGENT_MAX_CONCURRENCY` | Agent | Work packets that the agent runs at the same time (default `4`) |
| `CLOACINA_AGENT_DRAIN_SECONDS` | Agent | Drain time on SIGTERM before the agent gives back the rest (default `25`) |
| `CLOACINA_AGENT_POOL` | Agent | The agent pool of the agent (not set: `default`) |
| `CLOACINA_AGENT_CPU` | Agent | Total CPU that the agent reports for task placement (not set: none) |
| `CLOACINA_AGENT_MEMORY` | Agent | Total memory of the agent, for task placement and task memory limits (not set: none) |
| `CLOACINA_AGENT_RESERVED_MEMORY` | Agent | The memory that the agent keeps for itself (default `128Mi`) |
| `CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR` | Agent | Address-space ceiling of the worker of a task, as a multiple of its memory limit (default `8`; `0` = none) |
| `CLOACINA_AGENT_WARM_WORKERS` | Agent | Most idle warm workers (default: max concurrency; `0` = none) |
| `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS` | Agent | Idle time of a warm worker (default `60`) |
| `CLOACINA_AGENT_WARM_WORKER_MAX_JOBS` | Agent | Most work packets of one worker process (default `100`) |
| `CLOACINA_AGENT_WARM_WORKER_MAX_MEMORY_PERCENT` | Agent | Memory that a warm worker can hold after a work packet, as a share of its limit (default `50`) |
| `CLOACINA_AGENT_LOG_FORMAT` | Agent; Server (actuator) | Format of the log lines of the agent: `text` (default) or `json`. On the server: the format of the agents that the actuator starts |
| `CLOACINA_AGENT_TASK_OUTPUT_MASKING` | Agent | Replace the exact values of the secrets of a task with `***` in its output (default `true`) |
| `CLOACINA_COMPILER_METRICS_BIND` | Compiler | Separate listener for `/metrics` |
| `CLOACINA_COMPILER_BUILD_TIMEOUT_S` | Compiler | Longest time of one build (default `600`) |
| `CLOACINA_COMPILER_DESCRIBE_TIMEOUT_S` | Compiler | Longest time of the describe step (default `120`) |
| `CLOACINA_COMPILER_VENDOR_DIR` | Compiler | `CARGO_HOME` that points to a vendored source tree |
| `CLOACINA_COMPILER_BUILD_RLIMIT_CPU` / `_MEM` / `_FILES` / `_PROCS` | Compiler | `setrlimit` limits of each build (Linux) |
| `CLOACINA_COMPILER_PYTHON_*` | Compiler | Python vendoring settings |
| `CLOACINA_TENANT_SCHEMA` | Compiler | Limit the compiler to the schema of one tenant |
| `CLOACINA_BUILD_TARGET` | Compiler | Run as a per-target compiler for this triple (for example `x86_64-linux`) |
| `CLOACINA_BUILD_TARGET_PACKAGE` | Compiler | Limit the per-target scan to one package name |
| `CLOACINA_COMPILER_DEV_WORKSPACE` | Compiler (development) | `[patch.crates-io]` to local crates; not for production |
| `CLOACINA_OIDC_ISSUER` | Server | OIDC issuer URL (turns on SSO login with the client ID and the redirect URI) |
| `CLOACINA_OIDC_CLIENT_ID` | Server | OIDC client ID |
| `CLOACINA_OIDC_CLIENT_SECRET` | Server | OIDC client secret (empty for public PKCE clients) |
| `CLOACINA_OIDC_REDIRECT_URI` | Server | OIDC callback URL (matches `/v1/auth/callback`) |
| `CLOACINA_OIDC_SCOPES` | Server | Scopes that the login asks for (default `openid,email,profile,groups`) |
| `CLOACINA_OIDC_MAP` | Server | Allowlist of claims to `{tenant, role}`; the server denies an identity that matches no rule |
| `CLOACINA_OIDC_SESSION_MAX_AGE_S` | Server | Lifetime of an OIDC login session (default `28800`) |
| `CLOACINA_OIDC_GROUP_CHECK_INTERVAL_S` | Server | Interval of the group check at refresh (default `3600`) |
| `CLOACINA_OIDC_SUCCESS_REDIRECT` | Server | Browser redirect URL after a good login; not set returns the memberships as JSON |
| `CLOACINA_DEMO_TENANT_KEYS` | Server (demo) | Fixed tenant keys, `tenant:key[:role],…`; demo stacks only |
| `CLOACINA_EMBEDDED_UI_SKIP_NPM` | Server build | With the `embedded-ui` feature: skip the UI build and use the existing `ui/dist` (the container builds make it in a separate stage) |
| `CLOACINA_VAR_*` | Library, Python | Registry variables |
| `CLOACINA_PROVIDER_PATH` | Library, Computation Graph, Python | Provider search folder of `constructor!(from = …)` (default `./providers`) |
| `CLOACINA_PYTHON_IMPORT_TIMEOUT_SECS` | Python package loader | Time limit of the import of a Python package (default `60`) |
| `RUST_LOG` | All | Log filter |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Server (telemetry) | OTLP collector endpoint |
| `OTEL_SERVICE_NAME` | Server (telemetry) | Service name in traces |
| `CLOACINA_TEST_SCHEMA` | Tests | Schema of the test fixture |
| `CLOACINA_REPO` | Install script | GitHub repository to install from |

---

## See Also

- [Configuration Reference](../configuration/): the fields of `DefaultRunnerConfig` and the `config.toml` schema
- [CLI Reference](../cli/): command-line flags and the environment variables that they read
- [Server Flags](../server-flags/): every flag of `cloacina-server`, generated from the code
- [Production Deployment](../../how-to/service/production-deployment/): environment variables in production
