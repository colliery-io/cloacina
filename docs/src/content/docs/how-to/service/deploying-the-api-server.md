---
title: "Deploying the API Server"
description: "How to deploy the Cloacina HTTP API server with PostgreSQL, authentication, and production configuration"
sidebar:
  order: 55
---

This page tells you how to start the Cloacina API server from a binary or
from the container image. It also tells you how to get the first API key. The server keeps
its data in PostgreSQL. For the flags, see the
[server flag reference](../../../reference/server-flags/).

## Prerequisites

- The `cloacinactl` and `cloacina-server` binaries on your `PATH`, or Docker.
- A PostgreSQL server that you can reach, with a database for Cloacina. The
  server runs the migrations at start.

## Start the server

1. If you have no PostgreSQL server, start the one in the Docker Compose file
   of the repository:

   ```bash
   docker compose -f .angreal/docker-compose.yaml up -d
   ```

   This starts PostgreSQL 16 on **host port 15432**, with the user and
   password `cloacina:cloacina` and the database `cloacina`.

2. Start the server. `cloacinactl server start` runs the `cloacina-server`
   binary from your `PATH`.

   ```bash
   cloacinactl server start \
     --database-url postgresql://cloacina:cloacina@localhost:15432/cloacina \
     --bind 0.0.0.0:8080
   ```

   The default bind address is `127.0.0.1:8080` (loopback only). Use
   `0.0.0.0:8080` to accept connections from other hosts, for example in a
   container or behind a proxy.

3. Read the bootstrap key:

   ```bash
   cat ~/.cloacina/bootstrap-key
   ```

`cloacinactl server start` reads the database URL from the `--database-url`
flag, then `DATABASE_URL`, then `database_url` in `~/.cloacina/config.toml`.
The first source that has a value wins.

Give each deployment a database of its own, and a PostgreSQL server of its own
when you can. See
[One PostgreSQL server for each deployment](../../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).

### A database that requires TLS

The server opens two kinds of connection to Postgres: the pool, and one
`LISTEN` connection for each notification channel (`delivery_outbox`,
`fleet_result_inbox`, `cloacina_api_keys_revoked`). Both take TLS from
`sslmode` in the database URL, as libpq does. `PGSSLMODE` and
`PGSSLROOTCERT` stand in for a parameter that the URL does not give.

| `sslmode` | TLS | Certificate check |
|---|---|---|
| `disable` | No | None |
| `allow`, `prefer`, or none | When the server offers it | None |
| `require` | Yes | None; with `sslrootcert`, as `verify-full` |
| `verify-ca`, `verify-full` | Yes | Chain and host name |

For a managed Postgres with its own CA, such as Amazon RDS or Aurora with
`rds.force_ssl=1`, give the CA file in the URL:

```bash
export DATABASE_URL='postgres://cloacina:secret@db.example.com:5432/cloacina?sslmode=verify-full&sslrootcert=/etc/cloacina/rds-ca.pem'
```

The `LISTEN` connections trust the host's native roots and the extra CA
file (`--extra-ca-bundle`, `CLOACINA_EXTRA_CA_BUNDLE`) as well as
`sslrootcert`. The pool trusts only `sslrootcert`, so name the CA there when
you check certificates.

The operational endpoints `/health`, `/ready`, `/metrics` and
`/openapi.json` need no authentication and are at the root. All other routes
are under `/v1`. Use `/health` for the liveness probe and `/ready` for the
readiness check. `/ready` checks only the platform (the database and the
Python runtime), not the health of tenant work. See the
[HTTP API reference](../../../reference/http-api/).

## The bootstrap key

At each start, the server makes a platform admin API key when no **live
platform admin key** exists. A live platform admin key is an admin key of the
platform that has no revocation and is not past its expiry. Tenant keys do not count. Thus,
if you lose all platform admin keys, revoke them in the database and restart
the server.

The server writes the plaintext key to `bootstrap-key` in its home folder
(`~/.cloacina/bootstrap-key` by default), with mode `0600`. It writes over an
older file. To choose the key, give `--bootstrap-key` or
`CLOACINA_BOOTSTRAP_KEY` on that start. The server refuses a value that was a
key before and that you revoked: set a new value.

Keep this key in a safe place. Use it to create a named key for daily use:

```bash
curl -s -X POST http://localhost:8080/v1/auth/keys \
  -H "Authorization: Bearer $(cat ~/.cloacina/bootstrap-key)" \
  -H "Content-Type: application/json" \
  -d '{"name": "ci-deploy", "role": "write"}' | jq
```

The server gives the `key` field one time only. Keep it in your secret
manager. This endpoint makes a key of the built-in `public` tenant. For keys
of a named tenant, and to list and revoke keys, see
[Manage API Keys](../manage-api-keys/).

## Run the container image

The release workflow publishes `ghcr.io/colliery-io/cloacina-server` for
`linux/amd64` and `linux/arm64`.

| Tag | Updated |
|-----|---------|
| `latest` | Each release |
| `<X.Y.Z>` | Once: one release |
| `<X.Y>` | Each patch of that minor release |
| `nightly` | Each day at 03:00 UTC, from `main` |

```sh
docker run --rm \
  -e DATABASE_URL=postgres://cloacina:cloacina@host.docker.internal:5432/cloacina \
  -p 8080:8080 \
  ghcr.io/colliery-io/cloacina-server:latest \
  --bind 0.0.0.0:8080
```

The image:

- Uses the `debian:bookworm-slim` base, and contains the web UI.
- Runs as uid and gid `10001`, and exposes port `8080`.
- Sets `CLOACINA_HOME=/home/cloacina/.cloacina`. The bootstrap key is in that
  folder. A new container does not have the file: to keep the same key, set
  `CLOACINA_BOOTSTRAP_KEY`.
- Has no `HEALTHCHECK`, no `curl` and no `wget`. Probe `/health` and `/ready`
  from outside the container.

To build the image, run `docker build -t cloacina-server:dev .` in the
repository root.

### Docker Compose

[Run Cloacina with Docker Compose](../run-with-docker-compose/) shows a
compose file that starts PostgreSQL, the server and one compiler, with each
image pinned to the release. On that stack, a package builds and runs. The
page also has a second file that adds an agent, and the change for a named
tenant.

```bash
docker compose -f deploy/docker-compose/cloacina.yml up -d
docker compose -f deploy/docker-compose/cloacina.yml \
  exec cloacina-server cat /home/cloacina/.cloacina/bootstrap-key
```

### Agents on Docker are for one user

The compose files start no agent, or one agent that you give a key. With
`CLOACINA_FLEET_ACTUATOR=docker`, the server starts agent containers itself (see
[Deploy an agent fleet](../deploy-an-execution-agent-fleet/#docker-actuator-one-user)).
The Docker actuator is for one user: a laptop, one machine, development. The
containers of all tenants share one Docker host and one network, with no
namespaces and no network policies. The server logs a warning at start when
the actuator is `docker` and more than one tenant exists. For many teams,
deploy on [Kubernetes](../deploying-to-kubernetes/).

## Metrics on a separate address

By default, `/metrics` is on the address of the API, so each client that can
reach the API can read it. To serve it on a different address, give
`--metrics-bind` (`CLOACINA_METRICS_BIND`):

```bash
cloacina-server --bind 0.0.0.0:8080 --metrics-bind 127.0.0.1:9090
```

The main listener then answers 404 for `/metrics`. The Helm chart sets the
flag by default.

## Logging

The server writes its logs to stderr and to
`~/.cloacina/logs/cloacina-server.<date>.log` (one file per day, JSON lines).
`--log-format` sets the format of the stderr lines (`text` or `json`).
`RUST_LOG` sets the level, and `--verbose` gives `debug`.

At `info`, `debug` and `warn`, the log holds no value of the context of a
task. The server cuts the error message of a failed task to 300 characters
and adds `... [cut: 300 of <n> characters]`. The full message is on the task
(`last_error` and `error_details`).

The `trace` level writes task data, and `--verbose` does not turn it on. The
module `cloacina_server::routes::agent` writes the full result that an agent
reports, for all tenants. The module `cloacina::dispatcher::default` writes
the full error message of each failed task. Turn `trace` on for one module and
for a short time, and protect the log file as you protect the task data:

```bash
RUST_LOG=info,cloacina_server::routes::agent=trace cloacinactl server start --database-url postgresql://...
```

## TLS and shutdown

The server does not do TLS (Transport Layer Security). Put a reverse proxy in
front of it: see [Production Deployment](../production-deployment/) for Caddy
and nginx.

On `SIGINT` or `SIGTERM`, the server lets the HTTP requests in progress
finish, then stops.
