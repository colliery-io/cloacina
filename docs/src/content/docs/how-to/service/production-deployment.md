---
title: "How to Deploy Cloacina in Production"
sidebar:
  order: 30
  label: "Production Deployment"
---

This page tells you how to put `cloacinactl server start` behind a reverse
proxy that terminates TLS (Transport Layer Security).

## Prerequisites

- A PostgreSQL server that the server can reach.
- A reverse proxy (nginx, Caddy or Envoy).
- A TLS certificate (from Let's Encrypt, or self-signed for internal use).

## Why a reverse proxy

`cloacinactl server start` serves plain HTTP. Without a proxy that terminates
TLS, all traffic goes over the network as clear text. This traffic includes
API keys, tenant credentials and package uploads.

A reverse proxy also gives:

- TLS termination, with automatic renewal of the certificate (Caddy).
- Connection drain and load balance.
- Request logs and access control.

## Caddy

Caddy gets HTTPS certificates from Let's Encrypt itself.

1. Write a `Caddyfile`:

   ```
   cloacina.example.com {
       reverse_proxy localhost:8080
   }
   ```

2. Start Caddy:

   ```bash
   caddy run --config Caddyfile
   ```

## nginx

```nginx
server {
    listen 443 ssl http2;
    server_name cloacina.example.com;

    ssl_certificate /etc/ssl/certs/cloacina.pem;
    ssl_certificate_key /etc/ssl/private/cloacina.key;

    # WebSocket support
    location /v1/ws/ {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
    }

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;

        # Body size limit: the server's default --max-package-bytes (100 MiB)
        client_max_body_size 100m;
    }
}
```

## Start the server

```bash
# Basic start
cloacinactl server start \
  --database-url "postgres://user:pass@localhost:5432/cloacina" \
  --bind 127.0.0.1:8080

# With a bootstrap key that you choose
cloacinactl server start \
  --database-url "postgres://user:pass@localhost:5432/cloacina" \
  --bind 127.0.0.1:8080 \
  --bootstrap-key "clk_your_bootstrap_key_here"
```

Behind a reverse proxy, bind the server to `127.0.0.1` (local connections
only). Do not bind to `0.0.0.0` without TLS.

## Health checks

Set your load balancer to check these endpoints:

- **Liveness:** `GET /health` returns 200 while the process runs.
- **Readiness:** `GET /ready` returns 200 when the server can reach the
  database pool **and** the embedded Python runtime is usable. If not, it
  returns 503 with a fixed `reason` field. The reason is `database
  unreachable` or `python runtime unavailable; restart required`. A crashed
  computation graph does not fail readiness; see `GET /v1/health/graphs`.

## Docker Compose example

```yaml
services:
  postgres:
    image: postgres:16
    environment:
      POSTGRES_USER: cloacina
      POSTGRES_PASSWORD: cloacina
      POSTGRES_DB: cloacina
    volumes:
      - pgdata:/var/lib/postgresql/data

  cloacina:
    build: .
    # cloacina-server takes its flags directly (no subcommand). A bind to
    # 0.0.0.0 is safe here because the port is NOT published to the host:
    # only Caddy (443) is reachable from outside the compose network.
    command: ["--database-url", "postgres://cloacina:cloacina@postgres:5432/cloacina", "--bind", "0.0.0.0:8080"]
    depends_on:
      - postgres
    expose:
      - "8080"

  caddy:
    image: caddy:2
    ports:
      - "443:443"
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile

volumes:
  pgdata:
```

## Choose a deployment shape first

Before you go to production, make sure that you deploy the correct shape:
an embedded library, a local daemon, one server, or a server with a compiler
and an agent fleet. The decision table in
[When to Use Cloacina](../../../explanation/what-is-cloacina/#which-way-to-start)
gives the mode for each goal. This page is for the **server** shape. For a
fleet that scales out, see
[Deploy an agent fleet](../deploy-an-execution-agent-fleet/).

## Production readiness checklist

Do these checks before real traffic reaches a server. Each item links to the
page that gives the details.

**Network and transport**
- [ ] A reverse proxy terminates TLS (Caddy or nginx above). The server itself serves plain HTTP.
- [ ] The server binds to `127.0.0.1` or a private interface. Never bind to a `0.0.0.0` that the internet can reach without the proxy. Do not publish port `8080`.
- [ ] The `client_max_body_size` of the proxy agrees with `--max-package-bytes` of the server (default 100 MiB).
- [ ] The proxy passes the WebSocket upgrade headers. Live execution streams and event ingestion need them.

**Authentication and access**
- [ ] On the first start, you copy the bootstrap admin key into a secret manager. Then you remove the file `~/.cloacina/bootstrap-key` or lock it. The server shows the key one time only.
- [ ] Application clients use **tenant** keys (`cloacinactl key create … --role …`), never the admin key. See [01 - Deploy a Server](../../../tutorials/service/01-deploy-a-server/).
- [ ] If a browser UI calls the server from a different origin, you set up CORS (Cross-Origin Resource Sharing). Otherwise you do not.
- [ ] For CORS, you set `CLOACINA_CORS_ALLOWED_ORIGINS` (works with `cloacinactl server start`) or `--cors-allowed-origins` on `cloacina-server`. The value is the origin that users load the UI from. See [Deploy the Web UI](../deploy-the-web-ui/).

**Data and isolation**
- [ ] The server uses PostgreSQL. See [Database Backends](../../../explanation/service/database-backends/).
- [ ] You review the tenant isolation. Make sure that executions run against the schema of their own tenant. A runner with a wrong configuration can run against the wrong schema. See [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/).
- [ ] You have database backups and you tested a restore. See [Back Up and Restore](../backup-and-restore/).
- [ ] You chose a run history retention period. It is off by default: the server keeps run history for ever, and the database grows with each execution. See [Run history retention](#run-history-retention).

**Supply chain**
- [ ] If you do not trust all uploaders (many tenants, low trust), you require package signatures. The server then refuses unsigned packages. Without signatures, an untrusted uploader can make your compiler compile and run any code, and the compiler has no process sandbox. See [Require Signed Packages](../require-signed-packages/).

**Operations**
- [ ] The health checks of the load balancer use `GET /health` (liveness) and `GET /ready` (readiness: the database pool and the Python runtime).
- [ ] You scrape metrics from `/metrics` and you send traces. See [Observe Execution State](../observe-execution-state/).
- [ ] You tuned the runner for your load: the database connection pool, task concurrency and time limits. See [Performance Tuning](../../embed/running-embedded-in-production/).

## Run history retention

Each execution writes rows that stay after it finishes:

- one `workflow_executions` row;
- one `schedule_executions` row when a schedule started it;
- for each task, one `task_executions` row, one `task_execution_metadata` row
  and one `contexts` row with the full context JSON;
- for each state change, one `execution_events` row and one
  `delivery_outbox` row;
- for an execution of a packaged workflow, one
  `workflow_execution_package_pins` row for each package (the version it
  runs on);
- for each failed task attempt, one `task_attempt_errors` row;
- for each attempt of a task in a worker process of an agent, one
  `task_attempt_outputs` row. It holds the end of the output, at most
  `--task-output-max-bytes` (256 KiB by default).

A background retention job of the server can delete these rows. The periods
for run history and for the outbox are off by default. The period for task
output is on, at 30 days. If all periods are off, the job does not start.

| Setting | Env var | Default | What it does |
|---|---|---|---|
| `--run-history-retention-days` | `CLOACINA_RUN_HISTORY_RETENTION_DAYS` | `0` (off) | The job deletes an execution that finished (Completed, Failed or Cancelled) longer ago than this. It also deletes its task executions, the errors and output of their attempts, task metadata, contexts, execution events, recovery events, schedule executions, package version pins and the event pushes that still wait in `delivery_outbox`. `0` = off. |
| `--outbox-acked-retention-s` | `CLOACINA_OUTBOX_ACKED_RETENTION_S` | `0` (off) | The job deletes a `delivery_outbox` row this long after its ack. `0` = off: the server keeps acked rows for ever. |
| `--task-output-retention-days` | `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | `30` | The job deletes the stored output of a task attempt this long after the server stored it. This applies whether `--run-history-retention-days` is set or not. `0` = off. |
| `--retention-interval-s` | `CLOACINA_RETENTION_INTERVAL_S` | `300` | Seconds between passes. The first pass runs one interval after the start. |

Where to set them:

- **Helm chart `cloacina-server`:** the values `retention.runHistoryDays`,
  `retention.outboxAckedSeconds`, `retention.taskOutputDays` and
  `retention.intervalSeconds`. The chart defaults are the defaults of the
  server (`0`, `0`, `30`, `300`). An install keeps run history for ever until
  you set `retention.runHistoryDays`.

  ```sh
  helm upgrade cloacina oci://ghcr.io/colliery-io/charts/cloacina-server \
    --reuse-values --set retention.runHistoryDays=30
  ```

- **`cloacinactl server start`:** the same flags, the environment variables,
  or these keys of `[server]` in `config.toml`: `run_history_retention_days`,
  `outbox_acked_retention_s`, `task_output_retention_days` and
  `retention_interval_s`.

What to know:

- **The job deletes only finished executions.** It never touches an
  execution that is Pending, Running or Paused, however old. It deletes a
  context only when no remaining execution or task refers to it.
- **The delete is final.** After the period,
  `GET /v1/tenants/{tenant_id}/executions/{exec_id}` and the UI do not show
  the execution. To keep history longer (for an audit or for compliance),
  make the period longer, set it to `0`, or export the history before it
  expires.
- **The server keeps run history until you set a period.**
  `--run-history-retention-days` is `0` by default, so the job deletes no
  execution. When you set a period, the first passes delete each finished
  execution older than the period.
- **The server keeps acked outbox rows until you set a period.**
  `--outbox-acked-retention-s` is `0` by default. The job then deletes no
  acked `delivery_outbox` row. The table grows by one row for each message
  that its recipient acked. Such a message is an execution event for a
  subscriber, an alert, or, on an agent fleet, a task dispatch (its row holds
  the context of the task). These rows are queue records, not history. With
  `3600`, the job deletes each row one hour after its ack.
- **For each tenant.** Each pass covers the admin schema (`public`) and each
  tenant schema, with the same periods.
- **One replica at a time.** A PostgreSQL advisory lock controls each pass,
  so replicas do not do the work at the same time.
- **Task output goes after 30 days by default.** At 256 KiB for each attempt,
  1,000 attempts a day store at most 250 MiB a day. To keep the output, set
  `--task-output-retention-days 0`. To keep no output, set
  `--task-output-max-bytes 0`. See
  [The end of a task's output](../find-a-tasks-logs/#the-end-of-the-output-of-a-task).
- **Limited work.** For each schema, a pass deletes at most 5,000 executions,
  100,000 acked outbox rows and 10,000 task output rows. The next passes
  delete the rest. PostgreSQL uses the free space again after autovacuum. The
  files on disk do not get smaller without `VACUUM FULL`.
- **Watch the job.** `cloacina_retention_rows_deleted_total{table}` counts the
  deleted rows. `cloacina_retention_errors_total` counts the passes that
  failed. See the [metrics catalog](../../../reference/metrics-catalog/).
- **Log files are separate.** `--log-retention-days` limits the log files on
  disk and nothing else.

The row count of one execution is: 1 execution row, plus for each task 1 task
row, 1 metadata row, 1 context row and some event rows.

The daemon (`cloacinactl daemon`) and embedded applications do not run this
job. For them, `cloacinactl admin cleanup-events` deletes old
`execution_events` rows only. See
[Cleaning Up Events](../../embed/cleaning-up-events/).

## Upgrading the server

The [Compatibility Promise](../../../reference/compatibility-promise/) tells
you what each release keeps, the version skew that a server accepts, and the
upgrade order. The upgrade from 0.12 to 0.13.0 is a full stop. Stop each
server and compiler, then start 0.13.0
([why](../../../reference/compatibility-promise/#the-upgrade-to-0130-is-a-full-stop)).

For Kubernetes and Helm, use the rolling update in
[Deploying to Kubernetes](../deploying-to-kubernetes/#upgrades). For a server
that you manage yourself (`cloacinactl server start` or the container image),
do these steps:

1. **Back up the database.** Make a new backup
   ([Back Up and Restore](../backup-and-restore/)). If a migration fails, you
   can then go back.
2. **Stop the compilers and stop package uploads.** Stop each
   `cloacina-compiler` before the server upgrade. Send no package upload until
   each server runs the new version. Start the new compilers after the
   servers. A compiler runs no migration. If it starts before the server has
   migrated, it waits for the server (see [Schema versions](#schema-versions)).
3. **Pin the new version.** Deploy a specific image tag (for example
   `ghcr.io/colliery-io/cloacina-server:0.12.0`), never `:latest`. You can then
   do the same rollout again.
4. **Drain, then swap.** Stop new traffic at the reverse proxy. Let the
   requests in progress finish. Stop the old process. Start the new process
   with the **same** `DATABASE_URL`. See the migration details below.
5. **Wait for readiness.** Wait until `GET /ready` returns 200, then send
   traffic through the proxy again. A 200 tells you that the server reaches
   the database pool and that the Python runtime is usable.

The migrations at start:

- The server **runs the pending schema migrations at start**. You do no
  manual migration step.
- The start migrates the `public` schema, then the schema of each tenant, one
  after the other. A new tenant schema gets its migrations when you create the
  tenant.
- The pending migrations of one schema run in one transaction under a
  PostgreSQL advisory lock. If replicas start together, one runs the
  migrations. The others wait, then find nothing to do.
- If a migration fails, the server rolls back all pending migrations of that
  schema. The schema stays as it was.
- If the schema of a tenant fails, the server continues with the other
  tenants. It logs each failure with the name of the tenant. Then it exits
  with an error that names each tenant that failed. The schemas that migrated
  stay migrated. Fix the named schema and start the server again.
- A tenant schema with nothing pending costs one short transaction at start.

The server migrates a tenant schema at three times: when you create the
tenant, at each start of the server, and when a replica first opens the
tenant. A replica first opens a tenant before it makes the runner of the
tenant or serves a route of the tenant. The third time is for a tenant that
an older replica created during a rolling upgrade. The newer replica brings
the schema to its own level when it first opens the tenant. If that migration
fails, the replica logs the name of the tenant and makes no runner for it. It
answers `500 internal_error` for the routes of the tenant. It tries again at
the next request and at the next runner pass (every 30 seconds).

**Downtime:** a server with one replica is not available between the stop and
the readiness of the new process. For no downtime, run many replicas against
one PostgreSQL database (see
[Horizontal Scaling](../../../explanation/service/horizontal-scaling/)).
Then roll them one at a time behind the proxy.

**Upgrade note, cron schedules:** migration 060 adds a unique index on cron
schedules: one schedule for each workflow, cron expression and timezone. Named
instances are not in the index. A schema can hold the same schedule more than
once. Then the migration keeps the row with the latest `last_run_at`. It moves
the fire records (`schedule_executions`) of the other rows to that row, with
one record for each fire time. Then it deletes the other rows. The migration
does not change run history (`workflow_executions`).

**Upgrade note, secrets:** a task reads only the secrets that its package
declares (`secrets(...)` in `#[workflow]`, `@cloaca.workflow_secrets(...)`),
through the `$secret` bindings of the execution. Any other name answers
`secret not granted`, on agents and in the server process. Some packages
stop reading secrets until a new version declares them: a package that reads
a secret it does not declare, and a package built before `secrets(...)`. A
package with no metadata document reads no secret until its compiler
describes it. For each refusal, the server writes an audit row with the
action `secret.refused`, the secret name and the package. See
[Use Secrets in a Workflow](../../workflows/use-secrets/).

**Upgrade note, stored secrets bound to tenant and name:** each stored secret
is now bound to its tenant and its name. The data key of each tenant is bound
to its tenant (see [Secrets](../../../explanation/service/secrets/)). The
first start of the new server with `CLOACINA_SECRET_KEK` set rewrites the
secrets of `public` and of each tenant schema one time. It uses one
transaction for each schema, under the migration lock. Later starts find
nothing to rewrite. The operator does no step. What to expect:

- With many replicas, a replica of the old version fails each secret read and
  write of a tenant that the new version has rewritten. The error is a
  decryption error, until the old replica stops. A task that runs there and
  reads a secret fails. To prevent this, scale the old replicas to zero before
  the new one starts.
- During the roll, an old replica can write a new or rotated secret in the old
  form. A new server reads that secret only after its next start rewrites it.
  A rotate on the old replica after the rewrite of its tenant fails.
- If the data key of a schema does not unwrap under the KEK, the server leaves
  the schema as it is. At start it logs a warning that names the tenant. The
  server also leaves a secret row that does not decrypt, and names it the same
  way.
- A database error during the rewrite stops the start and names each schema.
  The schemas that the server rewrote stay rewritten.
- Rollback: the previous version cannot read rewritten secrets. Restore the
  backup from step 1, or create the secrets again.
- An embedded program that stores secrets with `SecretStore` calls
  `SecretStore::bind_stored_rows(org_id, kek)` one time for each `org_id`
  before it reads them.

**Upgrade note, graph firings with the fleet:** with `--default-executor
fleet`, a computation-graph firing that no agent takes now fails with its
reason. The reasons are: no package owns the graph, no agent of the tenant
has room, an agent refused it, or an enqueue error. Before, the server ran
such a firing in its own process. A tenant with graphs and no live agent sees
its firings fail. This also occurs during a short gap, for example a roll of
the agent pool. Each failure is in the recent fires of the reactor. A server
that cannot make the fleet graph executor at start does not start.

**Upgrade note, 0.13.0 is a full stop (the global tables move):** stop each
server replica, then start 0.13.0. Do not roll: a 0.12 replica does not work
after a 0.13.0 server has started. At its first start the server moves the
global tables from `public` into the schema `cloacina_global`. It does this
in one transaction under the migration lock. The global tables are:

- API keys and their sessions, local accounts, WebSocket tickets, the login
  throttle and OIDC login flows;
- audit rows;
- agent pools, limits, desired counts and scale state, fleet agents and the
  result inbox;
- signing keys, trusted keys and trust grants;
- reactor owner addresses.

Later starts find nothing to move. The operator does no step other than the
stop. What to expect:

- **The outbox:** some rows of `public.delivery_outbox` move to
  `cloacina_global.delivery_outbox` with their delivery state. These are all
  rows that are not run-finished notices: work packets for agents, WebSocket
  deliveries and reactor events. The new servers deliver them from there. The
  pending run-finished notices of `public` stay in `public.delivery_outbox`.
  The alert sender sends them after the start. If an agent ran a work packet
  at the stop, the new server takes it over as a dispatch whose replica
  stopped.
- **Reactor and accumulator state:** the reactors and accumulators of each
  tenant now keep their state, firings and recovery events in the schema of
  the tenant. The server does not move the state that the graphs of named
  tenants had in `public`, because that state has no tenant. Their reactors
  and accumulators start one time with no saved state. The graphs of `public`
  keep their state.
- **The reserved name:** a tenant with the name `cloacina_global` stops the
  start. Tenant create refuses the name.
- **Rollback:** the previous version does not run on the moved schema.
  Restore the backup from step 1.

**Upgrade note, active packages (from 0.12):** migration 052 changes which
package version is active. The active version is now the newest version that
is not superseded and whose build succeeded. The 0.12 servers read the active
version as the newest version that is not superseded. While both run, the two
read a new upload differently until its build ends. Step 2 (no uploads while
the servers roll) prevents such a version during the upgrade.

### Schema versions

Each schema records the release that last migrated it, in the table
`cloacina_schema_release`. This applies to `public`, to each tenant schema,
and to the SQLite file of an embedded runner or of `cloacinactl daemon`. The
binary that runs the migrations writes the release in the same transaction.
It only makes the release higher. Before it migrates, a binary reads it:

| The schema was last migrated by | What the binary does |
|---|---|
| no release (a schema from before the table), an older release, or its own minor | runs the pending migrations and records its release |
| the next minor (one minor ahead) | runs no migration, logs a warning with both releases, and starts. This is the server of the previous minor during a rolling upgrade |
| a release more than one minor ahead, or another major | refuses: the server and the daemon exit, the server does not open a tenant schema, and the error names both releases |

Only the server, an embedded runner and `cloacinactl daemon` migrate.
`cloacina-compiler` runs no migration. At start it reads its schema. If the
schema does not have all migrations of its binary, the compiler waits for the
server. It logs both releases every 30 seconds, and exits after 10 minutes. On
a schema more than one minor ahead, it exits at once and names both releases.

Migrations go forward only. No release reverts a migration. An older release
does not run on a schema more than one minor ahead of it. Each migration of a
minor keeps the server of the previous minor working on the new schema. It
only adds tables, nullable columns, columns with a default, and indexes. A
column or table that the previous minor uses goes away one minor later. The
exception is 0.13.0: the move of the global tables to `cloacina_global` needs
a full stop (see the upgrade note above).

**Rollback:** if the new version fails readiness, start the previous pinned
tag again on the same database. The previous minor runs on the new schema. To
go back further, or if the previous version does not work on the new schema,
restore the backup from step 1. There is no downgrade of a schema.
