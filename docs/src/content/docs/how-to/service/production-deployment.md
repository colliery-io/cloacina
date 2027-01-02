---
title: "How to Deploy Cloacina in Production"
sidebar:
  order: 30
  label: "Production Deployment"
---

This page tells you how to put `cloacina-server` behind a reverse proxy that
terminates TLS (Transport Layer Security). It also gives the checks before
real traffic arrives, the run history retention and the upgrade. This page is
for the **server** shape. To choose a shape, see
[When to Use Cloacina](../../../explanation/what-is-cloacina/#which-way-to-start).

## Prerequisites

- A PostgreSQL server that the server can reach.
- A reverse proxy (nginx, Caddy or Envoy), and a TLS certificate.

The server serves plain HTTP. Without a proxy that terminates TLS, API keys,
credentials and package uploads go over the network as clear text.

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

Behind a reverse proxy, bind the server to `127.0.0.1` (local connections
only). Do not bind to `0.0.0.0` without TLS. See
[Deploying the API Server](../deploying-the-api-server/).

## Production readiness checklist

Do these checks before real traffic reaches a server.

**Network and transport**
- [ ] A reverse proxy terminates TLS (Caddy or nginx above). The server itself serves plain HTTP.
- [ ] The server binds to `127.0.0.1` or a private interface. Never bind to a `0.0.0.0` that the internet can reach without the proxy. Do not publish port `8080`.
- [ ] The `client_max_body_size` of the proxy agrees with `--max-package-bytes` of the server (default 100 MiB).
- [ ] The proxy passes the WebSocket upgrade headers. Live execution streams and event ingestion need them.

**Authentication and access**
- [ ] On the first start, you copy the bootstrap admin key into a secret manager. Then you remove the file `~/.cloacina/bootstrap-key` or lock it. The server shows the key one time only.
- [ ] Application clients use **tenant** keys (`cloacinactl key create … --role …`), never the admin key. See [01 - Deploy a Server](../../../tutorials/service/01-deploy-a-server/).
- [ ] Only if a browser UI calls the server from a different origin: you set `CLOACINA_CORS_ALLOWED_ORIGINS` (Cross-Origin Resource Sharing) to the origin of the UI. See [Deploy the Web UI](../deploy-the-web-ui/).

**Data and isolation**
- [ ] The server uses PostgreSQL. See [Database Backends](../../../explanation/service/database-backends/).
- [ ] Staging and production have a PostgreSQL server each. When they share one, no tenant name is in the two, and you dropped the database roles of 0.15. See [One PostgreSQL server for each deployment](../../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).
- [ ] You review the tenant isolation. Make sure that executions run against the schema of their own tenant. A runner with a wrong configuration can run against the wrong schema. See [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/).
- [ ] You have database backups and you tested a restore. See [Back Up and Restore](../backup-and-restore/).
- [ ] You chose a run history retention period. It is off by default: the server keeps run history for ever, and the database grows with each execution. See [Run history retention](#run-history-retention).

**Supply chain**
- [ ] If you do not trust all uploaders, you require package signatures. Without them, an untrusted uploader can make your compiler run any code, with no process sandbox. See [Require Signed Packages](../require-signed-packages/).

**Operations**
- [ ] The health checks of the load balancer use `GET /health` (liveness) and `GET /ready` (readiness: the database pool and the Python runtime).
- [ ] You scrape metrics from `/metrics` and you send traces. See [Observe Execution State](../observe-execution-state/).
- [ ] You tuned the runner for your load: the database connection pool, task concurrency and time limits. See [Performance Tuning](../../embed/running-embedded-in-production/).
- [ ] If PgBouncer is between the server and PostgreSQL, it uses `pool_mode = session`. Cloacina runs `SET search_path` and `SET ROLE` as session settings when it takes a connection from its pool. In `transaction` mode, a later query can run on another connection, with a different schema.

## Run history retention

Each execution writes rows that stay after it finishes: the execution, its
tasks, their contexts, events and outbox rows, and the errors and output of
their attempts. A background retention job of the server can delete these
rows. If all periods are off, the job does not start.

| Setting | Default | What it does |
|---|---|---|
| `--run-history-retention-days` | `0` (off) | Delete an execution that finished longer ago than this, with its rows. |
| `--outbox-acked-retention-s` | `0` (off) | Delete a `delivery_outbox` row this long after its ack. |
| `--task-output-retention-days` | `30` | Delete the stored output of a task attempt this long after the server stored it. |
| `--retention-interval-s` | `300` | Seconds between passes. |

Each setting also has an environment variable, a `[server]` key in
`config.toml` and a Helm value (`retention.runHistoryDays`,
`retention.outboxAckedSeconds`, `retention.taskOutputDays`,
`retention.intervalSeconds`). See the
[server flags](../../../reference/server-flags/#cloacina-server--run-history-retention-days).

What to know:

- **The job deletes only finished executions** (Completed, Failed or
  Cancelled), with their task rows, contexts, events, pins and waiting
  outbox rows. It never touches a Pending, Running or Paused execution.
- **The job also deletes contexts that no execution uses**, when they are older
  than the period. An example is the input of an execution after its output took
  its place. For each schema, a pass deletes at most 12,500 of them.
- **The delete is final.** The API and the UI then do not show the
  execution. To keep history for an audit, make the period longer, or export
  the history before it expires.
- **Acked outbox rows are queue records, not history.** On an agent fleet,
  a dispatch row holds the context of the task. With `3600`, the job deletes
  each row one hour after its ack.
- **Each pass covers `public` and each tenant schema**, on one replica at a
  time (an advisory lock). For each schema, a pass deletes at most 5,000
  executions, 100,000 acked outbox rows and 10,000 task output rows.
  PostgreSQL uses the free space again after autovacuum; the files get
  smaller only with `VACUUM FULL`.
- **Task output:** at 256 KiB for each attempt, 1,000 attempts a day store at
  most 250 MiB a day. To keep no output, set `--task-output-max-bytes 0`. See
  [The end of a task's output](../find-a-tasks-logs/#the-end-of-the-output-of-a-task).
- **Watch the job** with `cloacina_retention_rows_deleted_total{table}` and
  `cloacina_retention_errors_total`.
- `--log-retention-days` limits the log files on disk and nothing else.

The daemon and embedded applications do not run this job. For them,
`cloacinactl admin cleanup-events` deletes old `execution_events` rows only.
See [Cleaning Up Events](../../embed/cleaning-up-events/).

## Upgrading the server

The [Compatibility Promise](../../../reference/compatibility-promise/) tells
you what each release keeps, the version skew that a server accepts, and the
upgrade order. The upgrade from 0.12 to 0.13.0 is a full stop. Stop each
server and compiler, then start 0.13.0
([why](../../../reference/compatibility-promise/#the-upgrade-to-0130-is-a-full-stop)).

An upgrade from 0.12 or older must pass through a release from 0.13.0 to
0.15.x. Those releases rewrite the stored secrets at the first start, bound to
their tenant and name. Later releases do not rewrite them and refuse a secret
in the old form. At start, the server logs a warning that names each tenant
whose data key does not unwrap in the bound form
(`secrets cannot be read: the tenant's data key does not unwrap in the bound form`).

For Kubernetes and Helm, see
[Deploying to Kubernetes](../deploying-to-kubernetes/#upgrades): the steps
of the upgrade from 0.12 to 0.13.0, and the rolling update after it. For a server
that you manage yourself (`cloacinactl server start` or the container image),
do these steps:

1. **Back up the database.** Make a new backup
   ([Back Up and Restore](../backup-and-restore/)). If a migration fails, you
   can then go back.
2. **Stop the compilers and stop package uploads.** Stop each
   `cloacina-compiler` before the server upgrade. Send no package upload until
   each server runs the new version. Start the new compilers after the
   servers.
3. **Pin the new version.** Deploy a specific image tag (for example
   `ghcr.io/colliery-io/cloacina-server:0.15.0`), never `:latest`.
4. **Drain, then swap.** Stop new traffic at the reverse proxy. Let the
   requests in progress finish. Stop the old process. Start the new process
   with the **same** `DATABASE_URL`.
5. **Wait for readiness.** Wait until `GET /ready` returns 200, then send
   traffic through the proxy again.

The server runs the pending migrations at start: `public`, then each tenant
schema. The pending migrations of one schema run in one transaction under a
PostgreSQL advisory lock, so replicas that start together run them one time.
A migration that fails rolls back all pending migrations of that schema. If
the schema of a tenant fails, the server continues with the other tenants,
then exits with an error that names each tenant that failed. Fix the named
schema and start the server again.

A replica also migrates a tenant schema when it first opens the tenant: a
tenant that an older replica created during a rolling upgrade. If that
migration fails, the replica answers `500 internal_error` for the routes of
the tenant, and tries again at the next request and runner pass.

**Downtime:** a server with one replica is not available between the stop and
the readiness of the new process. For no downtime, run many replicas against
one PostgreSQL database (see
[Horizontal Scaling](../../../explanation/service/horizontal-scaling/)).
Then roll them one at a time behind the proxy.

Each release lists its upgrade notes in the
[changelog](https://github.com/colliery-io/cloacina/blob/main/CHANGELOG.md) (migrations, changed behaviour, and the steps that
some upgrades need). Read them before you upgrade.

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
| 0.16, and the binary is of 0.15 or older | refuses: see [The full stop at 0.16.0](#the-full-stop-at-0160) |

Only the server, an embedded runner and `cloacinactl daemon` migrate. The
compiler waits for the server: see
[The schema check at start](../running-the-compiler/#the-schema-check-at-start).
For the rules that each migration keeps, see
[The database schema](../../../reference/compatibility-promise/#the-database-schema).

### The full stop at 0.16.0

No server, compiler or agent of 0.15 works beside 0.16. Stop each of them
before you start 0.16.0. The later upgrades, for example from 0.16.0 to 0.16.1
or to 0.17, are rolling upgrades again.

0.16 refuses the parts of an earlier release that still run:

| Part of 0.15 | What happens |
|---|---|
| A server, a compiler, an embedded runner or a daemon that starts after 0.16 migrated the schema | It exits. Its error has the text `the schema's release row cannot be read ('0.16.0 (full stop: use release 0.16 here, or restore the backup from before the upgrade)'`. |
| A server that still runs when a server of 0.16 starts | The server of 0.16 exits and changes nothing. The server of 0.15 continues to run. |
| An agent | The server of 0.16 refuses its register with `agent_version_unsupported` and its heartbeat with `agent_not_registered`. The agent logs the error and tries again each 60 seconds. Upgrade the agent. |

0.16 does not find a compiler or an embedded runner of 0.15 that still runs.
Stop these yourself.

If the server of 0.16 finds a server of 0.15, its error starts with the number
of open connections. It names the process id, the role and the address of the
first 5:

```text
2 connection(s) of a server of an earlier release are open on this database: pid 412 of public$server from 192.0.2.10, ...
```

1. Stop the server at each address of the error.
2. Start the server of 0.16 again.

PostgreSQL can keep the connection of a server that stopped without a clean
end, for example after the loss of a host. Such a connection stops the
upgrade for 1 minute after its last statement. If the error stays after that
minute, make sure that no server of 0.15 runs, then end the connections:

```sql
SELECT pg_terminate_backend(pid)
FROM pg_stat_activity
WHERE datname = current_database()
  AND application_name LIKE '%$server';
```

SQLite has no list of connections. Stop each process that uses the database
file before you start 0.16 on it.

**Rollback:** if the new version fails readiness, start the previous pinned
tag again on the same database. The previous minor runs on the new schema.
From 0.16 to 0.15, restore the backup: 0.15 refuses the schema of 0.16. To
go back further, or if the previous version does not work on the new schema,
restore the backup from step 1. There is no downgrade of a schema. From 0.13.0
to 0.12, restore the backup: 0.12 does not run once 0.13.0 has moved the
global tables.
