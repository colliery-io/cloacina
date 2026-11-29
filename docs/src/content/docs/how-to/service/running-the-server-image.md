---
title: "Running the `cloacina-server` Docker image"
description: "Pull, run, and configure the official cloacina-server container from ghcr.io"
sidebar:
  order: 56
  label: "Running the cloacina-server Docker image"
---

The release workflow publishes the official `cloacina-server` image to the
GitHub Container Registry (ghcr.io) for each release tag. A nightly job
publishes an image of `main`. This page tells you how to pull, configure and
run the image.

## Pull the image

```sh
# Latest stable release
docker pull ghcr.io/colliery-io/cloacina-server:latest

# A specific version
docker pull ghcr.io/colliery-io/cloacina-server:0.12.0

# The nightly image of main (built each day at 03:00 UTC)
docker pull ghcr.io/colliery-io/cloacina-server:nightly
```

The image is multi-arch (`linux/amd64` and `linux/arm64`). Docker selects the
manifest of your platform.

## Tags

| Tag | Updated | Notes |
|-----|---------|-------|
| `latest`     | each release | The most recent release |
| `<X.Y.Z>`    | once          | One release |
| `<X.Y>`      | each patch    | Moves to the newest patch of that minor |
| `nightly`    | each day at 03:00 UTC | Built from `main` |

## Run the image

The server needs a PostgreSQL database. `DATABASE_URL` is the only required
environment variable.

```sh
docker run --rm \
  -e DATABASE_URL=postgres://cloacina:cloacina@host.docker.internal:5432/cloacina \
  -p 8080:8080 \
  ghcr.io/colliery-io/cloacina-server:latest \
  --bind 0.0.0.0:8080
```

The default bind address is `127.0.0.1:8080`, which is not reachable from
outside the container. Give `--bind 0.0.0.0:8080` to publish the port.

At start the server runs the migrations. On the first start it makes a
bootstrap API key and writes it to `/home/cloacina/.cloacina/bootstrap-key`.
To set the key yourself, give `-e CLOACINA_BOOTSTRAP_KEY=...`.

## Common configuration

Most flags also have an environment variable. `--bind` has none.

| Flag | Env | Purpose |
|------|-----|---------|
| `--bind` | none | Bind address (default `127.0.0.1:8080`; use `0.0.0.0:8080` in a container) |
| `--metrics-bind` | `CLOACINA_METRICS_BIND` | A separate address for `/metrics`; the main listener then answers 404 for it (default: `/metrics` on `--bind`) |
| `--database-url` | `DATABASE_URL` | PostgreSQL connection string |
| `--home` | `CLOACINA_HOME` | Home folder for the bootstrap key and the logs (the image sets `/home/cloacina/.cloacina`) |
| `--bootstrap-key` | `CLOACINA_BOOTSTRAP_KEY` | The first admin API key |
| `--require-signatures` | `CLOACINA_REQUIRE_SIGNATURES` | Refuse unsigned packages |
| `--verification-org-id` | `CLOACINA_VERIFICATION_ORG_ID` | A server-wide trusted organization UUID for signature verification (optional) |
| `--tenant-runner-cache-size` | `CLOACINA_TENANT_RUNNER_CACHE_SIZE` | Warning limit on tenant runners (default 256); the server stops no runner at the limit |

The image sets `CLOACINA_HOME=/home/cloacina/.cloacina`. The server and
`cloacinactl` in the image use that folder as their home. The `--home` flag
overrides the variable.

## Compose example

```yaml
services:
  postgres:
    image: postgres:16
    environment:
      POSTGRES_USER: cloacina
      POSTGRES_PASSWORD: cloacina
      POSTGRES_DB: cloacina
    volumes:
      - cloacina-pgdata:/var/lib/postgresql/data
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U cloacina"]
      interval: 5s
      retries: 12

  cloacina-server:
    image: ghcr.io/colliery-io/cloacina-server:latest
    depends_on:
      postgres:
        condition: service_healthy
    environment:
      DATABASE_URL: postgres://cloacina:cloacina@postgres:5432/cloacina
    command: ["--bind", "0.0.0.0:8080"]
    ports:
      - "8080:8080"

volumes:
  cloacina-pgdata:
```

The image has no `HEALTHCHECK`. It also has no `curl` and no `wget`, so a
health check inside the container cannot call `/health`. Probe `/health` and
`/ready` from outside the container: from your orchestrator, a load balancer,
or the Helm chart probes.

## Image properties

- Base: `debian:bookworm-slim`, with `libpq5`, `ca-certificates`,
  `libpython3.11`, `libsasl2-2` and `libssl3`.
- The web UI is in the server binary.
- Runs as a user that is not root (uid `10001`, gid `10001`).
- Exposes port `8080`.
- The label `org.opencontainers.image.source` links the image to the
  repository on ghcr.io.

## Build the image locally

1. Build the image from the repository root:

   ```sh
   docker build -t cloacina-server:dev .
   ```

2. Check the binary:

   ```sh
   docker run --rm cloacina-server:dev --version
   ```

The `Dockerfile` is in the repository root. The `.dockerignore` file keeps
build output and development files out of the build context.

## See also

- [Deploying the API Server](../deploying-the-api-server/): the configuration
  of the server (authentication, signatures, tenants).
- [Production Deployment](../production-deployment/): scale and harden the
  server.
