---
title: "Deploying the API Server"
description: "How to deploy the Cloacina HTTP API server with PostgreSQL, authentication, and production configuration"
sidebar:
  order: 55
---

This page tells you how to start the Cloacina API server, set up
authentication and deploy the server to production. The server gives a
multi-tenant HTTP interface and keeps its data in PostgreSQL.

## Prerequisites

- The `cloacinactl` and `cloacina-server` binaries on your `PATH`.
- A PostgreSQL server that you can reach.
- A database for Cloacina. The server runs the migrations at start.

## Start the server

1. If you have no PostgreSQL server, start the one in the Docker Compose file
   of the repository:

   ```bash
   docker compose -f .angreal/docker-compose.yaml up -d
   ```

   This starts PostgreSQL 16 on **host port 15432**, with the user and
   password `cloacina:cloacina` and the database `cloacina`. The port is not
   5432, so it does not collide with another local PostgreSQL.

2. Start the server. `cloacinactl server start` runs the `cloacina-server`
   binary from your `PATH`.

   ```bash
   cloacinactl server start --database-url postgresql://cloacina:cloacina@localhost:15432/cloacina
   ```

   The default bind address is `127.0.0.1:8080` (loopback only). To accept
   connections from other hosts, set the bind address. Use `0.0.0.0:8080` for
   all interfaces, for example in a container or behind a proxy:

   ```bash
   cloacinactl server start \
     --database-url postgresql://cloacina:cloacina@localhost:15432/cloacina \
     --bind 0.0.0.0:8080
   ```

   At start the server connects to PostgreSQL, runs the pending migrations and
   starts to serve. The operational endpoints `/health`, `/ready`, `/metrics`
   and `/openapi.json` need no authentication and are at the root. All other
   routes are under `/v1` (for example `POST /v1/auth/keys`).

3. Read the bootstrap key. On the first start the server makes an admin API
   key and writes it to `bootstrap-key` in its home folder
   (`~/.cloacina/bootstrap-key` by default), with mode `0600`:

   ```bash
   cat ~/.cloacina/bootstrap-key
   ```

   Keep this key in a safe place. Until you create more keys, it is the only
   key that can authenticate.

## Bootstrap key options

The server makes the bootstrap key only when the database has no API key. You
can set the key in three ways:

- **Generated (the default).** The server makes a random key. You give no
  flag.
- **The flag.** Give the key on the first start:

  ```bash
  cloacinactl server start \
    --database-url postgresql://... \
    --bootstrap-key "my-secret-admin-key-here"
  ```

- **The environment variable:**

  ```bash
  export CLOACINA_BOOTSTRAP_KEY="my-secret-admin-key-here"
  cloacinactl server start --database-url postgresql://...
  ```

In each case the server writes the plaintext key to
`~/.cloacina/bootstrap-key` (mode `0600`). At later starts the database has
keys, so the server makes no bootstrap key.

## First setup: create an API key

Use the bootstrap key to create a named API key for daily use:

```bash
curl -s -X POST http://localhost:8080/v1/auth/keys \
  -H "Authorization: Bearer $(cat ~/.cloacina/bootstrap-key)" \
  -H "Content-Type: application/json" \
  -d '{"name": "ci-deploy", "role": "write"}' | jq
```

Response:

```json
{
  "id": "a1b2c3d4-e5f6-7890-abcd-ef1234567890",
  "name": "ci-deploy",
  "key": "clk_abc123...",
  "permissions": "write",
  "tenant_id": "public",
  "is_admin": false,
  "created_at": "2026-04-02T12:00:00+00:00",
  "expires_at": null,
  "max_priority": null
}
```

The server gives the `key` field one time only. Keep it in your secret
manager. Each authenticated endpoint needs the header
`Authorization: Bearer <key>`.

A key from this endpoint is a key of the built-in `public` tenant. To create a
key of a named tenant, use `POST /v1/tenants/{tenant_id}/keys`. See
[Manage API Keys](../manage-api-keys/).

## Health checks

The server has two health endpoints that need no authentication.

### Liveness: GET /health

`/health` returns 200 while the process runs. It does not check the database.

```bash
curl -s http://localhost:8080/health | jq
```

```json
{"status": "ok", "version": "0.12.0"}
```

`version` is the release of the server.

### Readiness: GET /ready

`/ready` returns 200 when the server can get a database connection from its
pool and the embedded Python runtime is usable. If not, it returns 503 with a
`reason` field: `database unreachable`, or `python runtime unavailable;
restart required`. The reason is a fixed string. Only the server log names
the package that stopped the Python runtime.

Readiness checks **only the health of the platform**. The health of tenant
work does not change `/ready`. For example, a computation graph of a bad
package that crashed does not fail `/ready`. With many replicas behind a load
balancer, one crashed graph would otherwise remove all replicas from the
pool. `GET /v1/health/graphs` and the metric `cloacina_component_health` show
crashed graphs.

```bash
curl -s http://localhost:8080/ready | jq
```

```json
{"status": "ready"}
```

Use `/health` for the liveness probe of a container. Use `/ready` for the
readiness check of a load balancer.

### Metrics on a separate address

`/metrics` has no authentication. By default it is on the address of the API,
so each client that can reach the API can read it. To serve it on a different
address, give `--metrics-bind`:

```bash
cloacina-server --bind 0.0.0.0:8080 --metrics-bind 127.0.0.1:9090
```

The server then serves `/metrics` only on `127.0.0.1:9090`, and
`0.0.0.0:8080/metrics` answers 404. The environment variable is
`CLOACINA_METRICS_BIND`. `cloacinactl server start` takes the same flag and
variable and gives them to the server. The Helm chart sets the flag by
default: see [Deploying to Kubernetes](../deploying-to-kubernetes/#metrics-and-prometheus).

## Production configuration

### Database URL

`cloacinactl server start` reads the database URL from three sources. The
first source that has a value wins:

1. The `--database-url` flag.
2. The `DATABASE_URL` environment variable.
3. `database_url` in `~/.cloacina/config.toml`.

To set it in the configuration file:

```bash
cloacinactl config set database_url "postgresql://cloacina:secret@db.example.com:5432/cloacina"
```

### Bind address

To accept connections on all interfaces, on one port:

```bash
cloacinactl server start --bind 0.0.0.0:8080
```

To accept local connections only (for a reverse proxy on the same host):

```bash
cloacinactl server start --bind 127.0.0.1:8080
```

### Logging

The server writes its logs to stderr and to
`~/.cloacina/logs/cloacina-server.<date>.log` (one file per day, JSON lines).
`--log-format` sets the format of the stderr lines: `text` (the default) or
`json`. `RUST_LOG` sets the level:

```bash
RUST_LOG=info cloacinactl server start --database-url postgresql://...
```

Use `--verbose` for debug lines when you look for the cause of a problem.

What the log holds of task data, by level:

- `info` and `debug`: the line for a result that an agent reports (`agent
  reported result`) names the agent, the task, the attempt, the duration, the
  kind of result and the size of its payload in bytes. It holds no value of
  the output context of the task. For a failure it holds the error message in
  the field `error`, cut as described below. The line `Context saved` lists
  the names of the context keys, not their values.
- `warn`: the line `Task failed` holds the error message of a failed task in
  the field `error`, cut as described below. Each runner writes this line,
  embedded runners too.
- `trace`: task data, see below.

In these two lines the server cuts the error message of a failed task to 300
characters. The length is fixed, and it counts characters, not bytes. The
server prints a message of 300 characters or fewer in full. For a longer
message it prints the first 300 characters and `... [cut: 300 of <n>
characters]`, where `<n>` is the length of the full message. The cut limits
how much of an error message the log holds. The first 300 characters can
still hold task data. The full message is on the task (`last_error`, and
`error_details` for a traceback, in
`GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`) and in the log at
`trace`.

The `trace` level writes task data. `--verbose` does not turn it on. Two
modules write it:

- `cloacina_server::routes::agent`: the full result of each result that an
  agent reports. This is the full output context of a success, and the full
  message of a failure or a refusal, for all tenants.
- `cloacina::dispatcher::default`: the full error message of each failed task
  (`Task failed: the full error message`).

Turn `trace` on for one module and for a short time. Protect the log file as
you protect the task data:

```bash
RUST_LOG=info,cloacina_server::routes::agent=trace cloacinactl server start --database-url postgresql://...
RUST_LOG=info,cloacina::dispatcher::default=trace cloacinactl server start --database-url postgresql://...
```

## TLS termination

The API server does not do TLS (Transport Layer Security). Put a reverse
proxy in front of it for HTTPS.

### Caddy example

```
api.example.com {
    reverse_proxy localhost:8080
}
```

Caddy gets and renews the certificate itself.

### Nginx example

```nginx
server {
    listen 443 ssl;
    server_name api.example.com;

    ssl_certificate     /etc/letsencrypt/live/api.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/api.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

## Docker deployment

### docker-compose.yaml

The repository has a compose file at `deploy/docker-compose/cloacina.yml`. It
starts one PostgreSQL, one `cloacina-server` (the HTTP API and the
reconciler) and one `cloacina-compiler` (the build service). A package
upload stays `pending` until the compiler builds it. The server and the
compiler work together only through the shared database.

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
    ports:
      - "5432:5432"
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U cloacina"]
      interval: 10s
      timeout: 5s
      retries: 5

  cloacina-server:
    image: ghcr.io/colliery-io/cloacina-server:latest
    command:
      - "--bind"
      - "0.0.0.0:8080"
      - "--database-url"
      - "postgres://cloacina:cloacina@postgres:5432/cloacina"
    depends_on:
      postgres:
        condition: service_healthy
    ports:
      - "8080:8080"
    volumes:
      - server-home:/var/lib/cloacina

  cloacina-compiler:
    image: ghcr.io/colliery-io/cloacina-compiler:latest
    command:
      - "--bind"
      - "0.0.0.0:9000"
      - "--database-url"
      - "postgres://cloacina:cloacina@postgres:5432/cloacina"
    depends_on:
      postgres:
        condition: service_healthy
    ports:
      - "9000:9000"
    volumes:
      - compiler-home:/var/lib/cloacina

volumes:
  pgdata:
  server-home:
  compiler-home:
```

In a real deployment, pin each image to a version tag. To start the stack:

```bash
docker compose -f deploy/docker-compose/cloacina.yml up -d
```

The server image sets its home to `/home/cloacina/.cloacina`, so the
bootstrap key is in that folder. The volume `server-home` at
`/var/lib/cloacina` is not the home of the server. To read the key:

```bash
docker compose -f deploy/docker-compose/cloacina.yml \
  exec cloacina-server cat /home/cloacina/.cloacina/bootstrap-key
```

A new container does not have the file. To keep the same key, set it with
`CLOACINA_BOOTSTRAP_KEY`.

### Agents on Docker are for one user

This compose file starts no agents. To make the server start agent containers
itself, set `CLOACINA_FLEET_ACTUATOR=docker` (see
[Deploy an agent fleet](../deploy-an-execution-agent-fleet/#docker-actuator-one-user)).
The Docker actuator is for one user: a laptop, one machine, development.

It is not for many teams on one server. The containers of all tenants share one
Docker host and one network, with no namespaces, no network policies and no
hardened pods. At start the server logs a warning when the actuator is
`docker` and more than one tenant exists. For many teams, deploy on
Kubernetes with `fleet.actuator=kubernetes` (see
[Deploying to Kubernetes](../deploying-to-kubernetes/)).

## Graceful shutdown

On `SIGINT` (Ctrl+C) or `SIGTERM`, the server lets the HTTP requests in
progress finish, then stops. Kubernetes and other orchestrators send
`SIGTERM` by default.

## API key management

### List the keys

```bash
curl -s http://localhost:8080/v1/auth/keys \
  -H "Authorization: Bearer $API_KEY" | jq
```

### Revoke a key

```bash
curl -s -X DELETE http://localhost:8080/v1/auth/keys/a1b2c3d4-e5f6-7890-abcd-ef1234567890 \
  -H "Authorization: Bearer $API_KEY" | jq
```

The server refuses a revoked key at once: when you revoke a key, each server
clears its key cache.

For all API endpoints (tenants, package upload, executions), see the
[HTTP API Reference](../../../reference/http-api/).
