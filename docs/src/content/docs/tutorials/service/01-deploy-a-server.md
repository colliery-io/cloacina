---
title: "01 - Deploy a Server"
description: "Start a cloacina-server, get the admin API key, create a tenant, upload a package, and run your first execution."
sidebar:
  order: 11
---

In this tutorial, you start a `cloacina-server` and a `cloacina-compiler` on one machine.
You get the bootstrap admin API key, create a tenant, upload a packaged workflow and run an execution.
Then you examine the execution through the HTTP API, the metrics and the logs.

## Prerequisites

- The `cloacinactl`, `cloacina-server` and `cloacina-compiler` binaries on your `PATH`.
  `cloacinactl server start` and `cloacinactl compiler start` run these binaries.
  - `cloacinactl`: install the binary of the release. See [Installing `cloacinactl`](../../../how-to/install/).
  - `cloacina-server` and `cloacina-compiler`: a release has no archive of these binaries.
    Build them from crates.io with the version of your `cloacinactl`:
    `cargo install cloacina-server@X.Y.Z cloacina-compiler@X.Y.Z`.
    The build needs Rust 1.100 or later, libpq and Python: see
    [Prerequisites](../../../how-to/install/#prerequisites).
    Each release also has container images of the server and the compiler: see
    [Container images](../../../how-to/install/#container-images).
- A PostgreSQL server that the Cloacina server can connect to.
  The `cloacina-server` binary of a release supports only PostgreSQL.
- `curl` and `jq`, for HTTP calls and to read JSON fields.

You do **not** need a `.cloacina` package. In step 8, you make one with `cloacinactl package new`.

## Step 1: Prepare the database

Make a database and a user for Cloacina:

```bash
createdb cloacina
psql -d cloacina -c "CREATE USER cloacina WITH PASSWORD 'changeme';"
psql -d cloacina -c "GRANT ALL PRIVILEGES ON DATABASE cloacina TO cloacina;"

export DATABASE_URL='postgres://cloacina:changeme@localhost/cloacina'
```

The server makes tenant schemas and tenant users. Thus the `cloacina` user also needs the
permission to create roles and schemas. See [Database Backends](../../../explanation/service/database-backends/).

The rest of the tutorial uses `$DATABASE_URL`.

## Step 2: Start the server

```bash
cloacinactl server start --bind 127.0.0.1:8080 --database-url "$DATABASE_URL" --single-trust
```

:::caution[Single trust is for one trusted team]
With `--single-trust`, the server runs tenant code in its own process. Every tenant can then reach
what the process holds: the database, the secrets key and the data of the other tenants.
Use it only on a machine where you trust every tenant as much as the server.
:::

This tutorial uses `--single-trust`, so you do not need agents.
Without single trust, the server runs no tenant code. It sends each task to the agent fleet, and
you must run agents for each tenant. See
[Deploy an Execution-Agent Fleet](../../../how-to/service/deploy-an-execution-agent-fleet/).

The server runs in the foreground. Open a second terminal for the next steps.

## Step 3: Get the bootstrap admin API key

At the first start, the server finds no live platform admin API key. Thus it makes an admin API key
and writes it to `~/.cloacina/bootstrap-key` with mode `0600`.
The server never writes the key to its log.

```bash
ADMIN_KEY=$(cat ~/.cloacina/bootstrap-key)
echo "Admin key captured: ${ADMIN_KEY:0:8}..."
```

> **Production note:** in a real deployment, put this key in your secret manager immediately.
> Then delete the file, or make sure that only the operator can read it.
> On the next start, the server finds the live admin API key and makes no new key.
> To rotate the key, or to recover when you lose all platform admin API keys, see
> [Rotate the bootstrap key](../../../how-to/service/configure-multi-tenant-deployment/#5-rotate-the-bootstrap-key).

Make sure that the server is up:

```bash
curl -s http://127.0.0.1:8080/health | jq .
# {"status": "ok", "version": "..."}

curl -s http://127.0.0.1:8080/ready | jq .
# {"status": "ready"}
```

## Step 4: Create a tenant

Each tenant is a PostgreSQL schema with its own database user.

```bash
cloacinactl tenant create acme \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
```

The response does **not** contain the password of the database user. To make sure that `acme` exists, run `cloacinactl tenant list` with the same flags.

## Step 5: Start the compiler for the tenant

The server does not build packages. A `cloacina-compiler` reads new packages from the database and builds them.
The reconciler of the server loads a package only after the compiler builds it. This applies to Python packages too.

A compiler builds the packages of one tenant. `--tenant-schema` names the tenant.
Without the flag, the compiler builds only the packages of the tenant `public`, and a package of `acme` stays `pending`.
Open a third terminal, set `DATABASE_URL` in it again, and start the compiler of `acme`:

```bash
cloacinactl compiler start --database-url "$DATABASE_URL" --tenant-schema acme
```

The compiler runs in the foreground. Go back to the second terminal for the next steps.

## Step 6: Create an API key for the tenant

Application clients use tenant API keys. A tenant API key cannot reach other tenants.
To make an API key for a **named** tenant, use the endpoint
`POST /v1/tenants/{tenant_id}/keys`. The `key` field of the response holds the plaintext key:

```bash
ACME_KEY=$(curl -s -X POST http://127.0.0.1:8080/v1/tenants/acme/keys \
    -H "Authorization: Bearer $ADMIN_KEY" \
    -H "Content-Type: application/json" \
    -d '{"name": "acme-tutorial", "role": "write"}' | jq -r '.key')

echo "Acme key captured: ${ACME_KEY:0:8}..."
```

> The response shows the plaintext `key` **only one time**. Keep it now, or make a new key later.
> The `id` UUID of a key list is *not* the key.
> For `cloacinactl key create` and the roles, see [Manage API Keys](../../../how-to/service/manage-api-keys/).

## Step 7: Configure a profile

Save the server URL and the API key in `~/.cloacina/config.toml`. Then the next commands do not need these flags:

```bash
cloacinactl config profile set acme-prod http://127.0.0.1:8080 --api-key "$ACME_KEY"

cloacinactl config profile use acme-prod
```

Now `cloacinactl` reads the server URL and the API key from the profile.
The profile keeps the key as a literal string. For production, use the `env:VAR` or `file:PATH`
schemes. See [API Key Schemes](../../../reference/cli/#api-key-schemes).

## Step 8: Upload a packaged workflow

Make a Python packaged workflow. Python is the default `--lang`.

```bash
cloacinactl package new hello-world
# created python workflow package at hello-world
# next: cloacinactl package validate hello-world

cloacinactl package validate hello-world
cloacinactl package pack hello-world
# hello-world-0.1.0.cloacina
```

`package pack` writes the archive in the current directory.
The scaffold has a workflow `hello_world` with two tasks, `hello` and `goodbye`.

Upload the archive:

```bash
cloacinactl package upload hello-world-0.1.0.cloacina --tenant acme
# f47ac10b-...   (the package ID)
```

With a tenant key, the upload also prints a line that starts with
`warning: the runs of this package are held to priority 5 or lower`. The
upload succeeded. The line tells the
[priority limit](../../../explanation/priority/#the-limit-of-a-publisher-and-of-a-creator) of the key. This package sets no priority, so the limit
changes nothing.

The compiler builds the package. Then the reconciler of the server loads it through its
[load steps](../../../explanation/service/reconciler-pipeline/). The server log in the first terminal shows the load.

Make sure that the workflow is visible. If you run this command immediately after the upload,
wait some seconds for the compiler and the reconciler:

```bash
cloacinactl workflow list --tenant acme
```

The list shows `hello_world`. If the list stays empty, read the build status of the package:

```bash
cloacinactl package inspect <package_id> --tenant acme
```

A `Build status` of `pending` after one minute means that no compiler builds the packages of `acme`.
The `Pending` line of the output says so. Make sure that the compiler of step 5 runs with `--tenant-schema acme`.

## Step 9: Run an execution

`--context` takes a **file path**, or `-` for stdin. The file contains the JSON of the first context.
It does not take inline JSON.

```bash
echo '{"input": "hello"}' > /tmp/context.json

cloacinactl workflow run hello_world --tenant acme --context /tmp/context.json
# 7d8e9f0a-1b2c-3d4e-5f60-718293a4b5c6   (the execution ID)
```

Keep the execution ID, and read the status of the execution:

```bash
EXEC_ID="7d8e9f0a-1b2c-3d4e-5f60-718293a4b5c6"

cloacinactl execution status "$EXEC_ID" --tenant acme
```

The `status` field changes to `Completed` when the two tasks complete.

Show the event log of each task:

```bash
cloacinactl execution events "$EXEC_ID" --tenant acme
```

Each row has the type of the event and the task. The output is similar to this:

```text
SEQ  CREATED_AT                        EVENT_TYPE          TASK_NAME                                ATTEMPT  DATA
1    2026-01-01T00:00:00.100000+00:00  task_marked_ready   acme::hello-world::hello_world::hello    -
2    2026-01-01T00:00:00.200000+00:00  task_completed      acme::hello-world::hello_world::hello    -
3    2026-01-01T00:00:00.300000+00:00  task_marked_ready   acme::hello-world::hello_world::goodbye  -
4    2026-01-01T00:00:00.400000+00:00  task_completed      acme::hello-world::hello_world::goodbye  -
5    2026-01-01T00:00:00.500000+00:00  workflow_completed  -                                        -
```

The two tasks of `hello_world` do not fail. A task that fails and has attempts left gets a
`task_retry_scheduled` row. Its `ATTEMPT` column has the number of the next attempt. Its
`DATA` column has the error of the attempt that failed, and the time of the next attempt:

```text
7    2026-01-01T00:00:00.200000+00:00  task_retry_scheduled  acme::etl::etl::load  2  error=… retry_at=2026-01-01T00:00:01.200000+00:00
8    2026-01-01T00:00:01.300000+00:00  task_completed        acme::etl::etl::load  -
```

A task with no attempt left gets a `task_failed` row, with the error in `DATA`.
On a terminal, the command cuts a long `DATA` cell. Add `-o json` to read all of it.

Show the context that each task wrote:

```bash
cloacinactl execution context "$EXEC_ID" --tenant acme
```

The first block is the context of the execution: the values at its end. Then there is one
block for each task, with the values that the task returned:

```text
--- execution (45 bytes) ---
{
  "done": true,
  "hello": "world",
  "input": "hello"
}
--- task acme::hello-world::hello_world::goodbye (45 bytes) ---
{
  "done": true,
  "hello": "world",
  "input": "hello"
}
--- task acme::hello-world::hello_world::hello (33 bytes) ---
{
  "hello": "world",
  "input": "hello"
}
```

List the executions of the tenant:

```bash
cloacinactl execution list --tenant acme
```

The `ORIGIN` column says what started each execution. `manual` is an execution that you
started with `workflow run`. An execution that a schedule started shows the schedule,
for example `cron nightly` or `trigger on_file`. `cloacinactl trigger list --tenant acme`
lists the schedules, with the last run and the next run of each.

## Step 10: Examine the metrics

The server records Prometheus metrics for each workflow and each task. Read them:

```bash
curl -s http://127.0.0.1:8080/metrics | grep -E '^cloacina_(workflows|tasks)_total'
```

The output is similar to this:

```text
cloacina_workflows_total{status="completed",reason="ok",workflow="hello_world",tenant="acme"} 1
cloacina_tasks_total{status="completed",reason="ok",...,tenant="acme"} 1
```

`cloacina_workflows_total` counts your one execution. `cloacina_tasks_total` counts the tasks that completed.
For all metrics and their labels, see the [Metrics Catalog](../../../reference/metrics-catalog/).

## Step 11: Examine the structured logs

The server writes JSON logs to `~/.cloacina/logs/`. It starts a new file each day, with a name
of the form `cloacina-server.YYYY-MM-DD.log`. Show the last lines of the newest file:

```bash
tail -n 20 "$(ls -t ~/.cloacina/logs/cloacina-server.*.log | head -n 1)" | jq .
```

Find the lines with your `request_id` and with the `execution_id` of the workflow.
The server sets the `x-request-id` response header on each request.
Use these IDs to connect an API call to the work that the server did for it.

## Step 12: Tear down

Stop the server and the compiler with Ctrl-C in their terminals. Then clean up:

```bash
# Delete the package
cloacinactl package delete <package_id> --tenant acme --force

# Delete the tenant
cloacinactl tenant delete acme --force \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"

# Delete the profile
cloacinactl config profile delete acme-prod
```

Run the package and tenant commands before you stop the server.
If you do not delete the package, it stays in the registry for the next start.

## Where to go next

- **Next: [02 — The Web UI](../02-the-web-ui/)**: operate and observe a server from the browser.
- [Configure a Multi-Tenant Deployment](../../../how-to/service/configure-multi-tenant-deployment/):
  multi-tenancy for production, and its operational limits.
- [Production Deployment](../../../how-to/service/production-deployment/):
  TLS termination, a reverse proxy and external secret management.
