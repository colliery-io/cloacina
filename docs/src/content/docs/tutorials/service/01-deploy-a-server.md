---
title: "01 - Deploy a Server"
description: "Start a cloacina-server, get the admin API key, create a tenant, upload a package, and run your first execution."
sidebar:
  order: 11
---

In this tutorial, you start a `cloacina-server` and a `cloacina-compiler` on one machine.
You get the bootstrap admin API key, create a tenant, upload a packaged workflow and run an execution.
Then you examine the execution through the HTTP API, the metrics and the logs.

## What you learn

- How to start `cloacina-server` on a new PostgreSQL database.
- How the server makes the bootstrap admin API key, where it writes the key, and why you get the key only one time.
- How to provision a tenant and an API key for the tenant.
- How to upload a `.cloacina` package and start an execution.
- How to examine the execution through the HTTP API, Prometheus metrics and structured logs.

## Prerequisites

- The `cloacinactl`, `cloacina-server` and `cloacina-compiler` binaries on your `PATH`.
  `cloacinactl server start` and `cloacinactl compiler start` run these binaries.
- A PostgreSQL server that the Cloacina server can connect to.
  The `cloacina-server` binary of a release supports only PostgreSQL.
- `curl` and `jq`, for HTTP calls and to read JSON fields.

You do **not** need a `.cloacina` package. In step 7, you make one with `cloacinactl package new`.

## Time estimate

15–20 minutes.

---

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

The output is similar to this:

```text
Starting API server
  Bind:     127.0.0.1:8080
  Database: postgres://cloacina:***@localhost/cloacina
  Home:     /home/you/.cloacina
Server running without TLS -- use a TLS-terminating reverse proxy (nginx, Caddy, Envoy) in production
...
API server is running on http://127.0.0.1:8080
  GET  /health     — liveness check
  GET  /ready      — readiness check
  GET  /metrics    — Prometheus metrics
  ...
```

The server runs in the foreground. Open a second terminal for the next steps.

## Step 3: Start the compiler

The server does not build packages. A `cloacina-compiler` reads new packages from the database and builds them.
The reconciler of the server loads a package only after the compiler builds it. This applies to Python packages too.
In the second terminal, start the compiler:

```bash
cloacinactl compiler start --database-url "$DATABASE_URL"
```

The compiler runs in the foreground. Open a third terminal for the next steps, and set `DATABASE_URL` in it again.

## Step 4: Get the bootstrap admin API key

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
> If you lose all platform admin API keys, revoke them in the database and start the server again.
> The server then makes a new bootstrap key.

Make sure that the server is up:

```bash
curl -s http://127.0.0.1:8080/health | jq .
# {"status": "ok", "version": "..."}

curl -s http://127.0.0.1:8080/ready | jq .
# {"status": "ready"}
```

## Step 5: Create a tenant

Each tenant is a PostgreSQL schema with its own database user.

```bash
cloacinactl tenant create acme \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
```

The response does **not** contain the password of the database user:

```json
{"name": "acme", "username": "acme", "description": null}
```

List the tenants to make sure that `acme` exists:

```bash
cloacinactl tenant list \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
```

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
> A key list shows the metadata (`id`, `name`, role), but never the plaintext. The `id` UUID is
> *not* the key.
>
> `cloacinactl key create acme-tutorial --role write --tenant acme` makes the same key through
> the same endpoint. Without `--tenant`, `key create` uses the endpoint `POST /v1/auth/keys`.
> That endpoint makes keys for the built-in tenant `public`.
> The role is `read`, `write`, `admin` or `agent`. The default role of `key create` is `read`.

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

`package pack` writes the archive in the current directory, and prints its path.
The scaffold has a workflow with two tasks, `hello_world` (`hello` → `goodbye`).
The tasks use bare `@cloaca.task` decorators, which is the usual shape of a packaged workflow.

Upload the archive:

```bash
cloacinactl package upload hello-world-0.1.0.cloacina --tenant acme
# f47ac10b-...   (the package ID)
```

The compiler builds the package. Then the reconciler of the server loads it through its
[load steps](../../../explanation/service/reconciler-pipeline/). The server log in the first terminal shows the load.

Make sure that the workflow is visible. If you run this command immediately after the upload,
wait some seconds for the compiler and the reconciler:

```bash
cloacinactl workflow list --tenant acme
```

The list shows `hello_world`.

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
Use these IDs to connect an API call to the work that the server did for it, and to its failures.

For more about observability, see [Observe Execution State](../../../how-to/embed/observe-execution-state/).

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

## What you built

You now have:

- A `cloacina-server` and a `cloacina-compiler` on PostgreSQL.
- A bootstrap admin API key, in your shell or in your secret manager.
- A tenant `acme` with its own API key.
- A `cloacinactl` profile that uses the tenant API key.
- A packaged workflow that the server loaded and executed one time.
- Views of the execution through the HTTP API, Prometheus metrics and structured logs.

## Where to go next

> **Do you want to add the web UI?** By default, the server **rejects browser requests from a different origin**.
> Before you connect the web UI to this server, allow the origin of the UI.
> With `cloacinactl server start`, add `--cors-allowed-origins https://ui.example.com`, or set the
> environment variable `CLOACINA_CORS_ALLOWED_ORIGINS=https://ui.example.com` before the start.
> The value is the URL that users open to load the UI. See
> [Deploy the Web UI](../../../how-to/service/deploy-the-web-ui/).

- **Next: [02 — The Web UI](../02-the-web-ui/)**: operate and observe a server from the browser.
- [Configure a Multi-Tenant Deployment](../../../how-to/service/configure-multi-tenant-deployment/):
  multi-tenancy for production, and its operational limits.
- [Production Deployment](../../../how-to/service/production-deployment/):
  TLS termination, a reverse proxy and external secret management.
- [Observe Execution State](../../../how-to/embed/observe-execution-state/):
  send metrics to Prometheus, and traces to OpenTelemetry.
- [The reconciler](../../../explanation/service/reconciler-pipeline/):
  what the reconciler did when it loaded the package.
