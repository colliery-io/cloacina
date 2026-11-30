---
title: "Compiler + Server Deployment Runbook"
description: "Runbook for deploying the cloacina-server and cloacina-compiler pair on bare metal, Docker Compose, and Kubernetes."
sidebar:
  order: 60
---

Cloacina runs as two processes: `cloacina-server` (the HTTP API and the
reconciler) and `cloacina-compiler` (the build service). They work together
through the shared database. There is no remote procedure call between them
and no leader election.

This runbook tells you how to deploy the pair in three environments: bare
metal, Docker Compose and Kubernetes. It also gives the settings to know and
the procedure for a build that does not finish.

[Run cloacina-compiler in Production](../running-the-compiler/) gives the
threat model and the procedure to curate vendored crates. This runbook is
about how to deploy the processes.

## Why two binaries

The history is in **ADR-0004** (Compiler Service Architecture). In short:

- The reconciler ran `cargo build` itself before. The server image then needed
  a full Rust toolchain, and the reconciler waited for each build.
- With a separate compiler, the server image has no toolchain, and builds
  scale out: add a compiler replica. On PostgreSQL the claim query uses
  `FOR UPDATE SKIP LOCKED`, so two compilers never claim the same row. On
  SQLite the single writer lock does the same.

The build queue is the table `workflow_packages`. The column `build_status`
(`pending` → `building` → `success` | `failed`) is the full protocol. A
compiler that builds a row refreshes `build_claimed_at` with heartbeats. A
sweeper sets a row back to `pending` when its heartbeats stop.

## Local or bare metal

Run each binary in its own terminal. Give both the same database URL.

1. Start the server:

   ```bash
   cloacinactl server start \
     --bind 127.0.0.1:8080 \
     --database-url "postgres://cloacina:cloacina@localhost:5432/cloacina"
   ```

2. Start the compiler:

   ```bash
   cloacinactl compiler start \
     --bind 127.0.0.1:9000 \
     --database-url "postgres://cloacina:cloacina@localhost:5432/cloacina"
   ```

3. Check the compiler:

   ```bash
   cloacinactl compiler status  # queue depth and the last builds
   cloacinactl compiler health  # exit 0 if up, 2 if not
   ```

`cloacinactl status` shows the daemon, the server and the compiler, one after
the other.

The compiler needs `cargo` and `rustc` on `PATH`. The server does not: it
loads each package from what the compiler stored in the database.

## Docker Compose

The folder `deploy/docker-compose/` has two files:

- **`cloacina.yml`**: PostgreSQL, the server and the compiler.
- **`cloacina-sqlite.yml`**: the server and the compiler on one SQLite file in
  a named volume, for a local demonstration on one machine. Do not use it in
  production.

```bash
# PostgreSQL stack
docker compose -f deploy/docker-compose/cloacina.yml up -d

# SQLite stack on one machine
docker compose -f deploy/docker-compose/cloacina-sqlite.yml up -d
```

The release workflow publishes the images
`ghcr.io/colliery-io/cloacina-server`, `ghcr.io/colliery-io/cloacina-compiler`
and `ghcr.io/colliery-io/cloacina-agent` for each release tag. Each image is
for `linux/amd64` and `linux/arm64`, with the tags `X.Y.Z`, `X.Y` and `latest`.
In a real deployment, pin each image to a version tag, not `latest`.

The Dockerfiles of those images:

- `Dockerfile` (repository root): the server. A `debian:bookworm-slim` runtime
  with no Rust toolchain and the web UI in the binary. It has the shared
  libraries of `rdkafka`, so Kafka stream accumulators work in a server
  container.
- `deploy/docker/compiler.Dockerfile`: the compiler. It is
  `rust:1.99.0-bookworm` with the toolchain, the `wasm32-wasip2` target and the
  C build chain that package builds link against. It holds no Cloacina source.
- `docker/Dockerfile.agent`: the agent. A `debian:bookworm-slim` runtime with
  the shared libraries that compiled packages link.

`docker/Dockerfile.compiler` is a development image. It holds the Cloacina
source for `--dev-workspace`, and the release workflow does not publish it.

## Kubernetes

The release workflow publishes the Helm chart of `cloacina-server` as an OCI
artifact at `ghcr.io/colliery-io/charts/cloacina-server`, with the version of
the release. The chart has its own PostgreSQL subchart. For the install
procedure, see [Deploying to Kubernetes (Helm)](../deploying-to-kubernetes/).

The agent chart is at `ghcr.io/colliery-io/charts/cloacina-agent`, with the
same version.

The server chart can also run a compiler. If you set `compiler.enabled=true`,
the chart adds a compiler `Deployment` that uses the database URL of the
server:

```bash
helm install cloacina oci://ghcr.io/colliery-io/charts/cloacina-server \
  --version X.Y.Z \
  --set database.url=postgres://user:pass@db:5432/cloacina \
  --set compiler.enabled=true
```

With `fleet.actuator=kubernetes` and `fleet.compiler.enabled=true` (the
default), the server runs one compiler per tenant, and the chart renders no
compiler of its own. See
[Compilers the server makes](../running-the-compiler/#compilers-the-server-makes).

The `compiler.*` values:

| Value | Default | Notes |
|---|---|---|
| `compiler.replicaCount` | `1` | Compiler pods. |
| `compiler.image.repository` | the server repository with `cloacina-compiler` in place of `cloacina-server` | `ghcr.io/colliery-io/cloacina-compiler` with the default server image. |
| `compiler.image.tag` | the chart's `appVersion` | |
| `compiler.bind` | `0.0.0.0:9000` | `--bind` of the compiler. |
| `compiler.pollIntervalMs` | `1000` | `--poll-interval-ms`. |
| `compiler.extraArgs` | `--cargo-flags-replace=build`, `--cargo-flags-replace=--lib` | More compiler flags. The default removes `--frozen --offline`, so builds in the cluster download crates. |
| `compiler.extraEnv` | `[]` | More environment variables of the compiler container. |
| `compiler.python.*` | see [Deploying to Kubernetes](../deploying-to-kubernetes/#the-compiler-and-python-dependencies) | Python vendoring settings. |
| `compiler.buildCacheSize` | `8Gi` | Size limit of the `emptyDir` at `/workspace/target`, and of the `emptyDir` of the cargo home at `/var/cloacina/cargo`. The chart passes `/workspace/target` as `--cargo-target-dir`, so cargo builds every package there and reuses compiled dependencies. The two volumes together can hold twice this. |
| `compiler.resources` | requests `500m`/`1Gi`, limits `2`/`4Gi` | Requests and limits of the compiler container. |
| `compiler.securityContext` | no privilege escalation, read-only root filesystem, all capabilities dropped | The hardening of the compiler container. |

The compiler pod has a read-only root filesystem. The pod writes to four
`emptyDir` volumes: `/workspace/target` (the cargo target folder), `/tmp`
(the `uv` cache, by default), `/home/cloacina` and `/var/cloacina/cargo` (the
cargo home). The chart sets `CLOACINA_HOME=/home/cloacina/.cloacina`, so the
compiler's logs and the unpacked packages are on the home volume, not on the
image's `/var/lib/cloacina`. It sets `HOME=/home/cloacina` and
`CARGO_HOME=/var/cloacina/cargo`, as the server does for a tenant compiler.
Thus cargo writes the crates that it fetches to the cargo home volume, not to the rust
image's `/usr/local/cargo`. The cargo home starts empty with each pod.

The compiler pods need no Service. If you read `/v1/status` from outside the
cluster, add one ClusterIP Service.

## Settings

The defaults suit most deployments. Change a setting only when you have
evidence that the default is wrong.

### Compiler

| Flag | Default | Notes |
|---|---|---|
| `--poll-interval-ms` | `2000` | How often the build loop looks for `pending` rows. A lower value picks up a build sooner and sends more queries to the database. |
| `--heartbeat-interval-s` | `10` | How often a compiler refreshes the heartbeat of the build it runs. |
| `--stale-threshold-s` | `60` | If `build_claimed_at` is older than this, the sweeper sets the row back to `pending`. Set it to at least 3 times `--heartbeat-interval-s`. |
| `--sweep-interval-s` | `30` | How often the sweeper looks for stale rows. |
| `--cargo-flag` | added to `build --release --lib --frozen --offline` | Repeatable. `--cargo-flags-replace` replaces the full list. |
| `--bind` | `127.0.0.1:9000` | The local `/health`, `/v1/status` and `/metrics` endpoints. |
| `--metrics-bind` (env `CLOACINA_COMPILER_METRICS_BIND`) | unset | A separate listener for `/metrics`. When it is set, `--bind` answers 404 for `/metrics`. |
| `--log-retention-days` | `14` | How many daily log files the compiler keeps. `0` keeps all. |

The compiler unpacks each source archive in `<home>/build-tmp`. No flag
changes this folder.

[Run cloacina-compiler in Production](../running-the-compiler/) gives the
security settings of the compiler, with the threat model. These are the
`--frozen --offline` cargo defaults, the `setrlimit` limits and the time
limit of a build.

### Server

The server serves `/metrics` with no authentication on the port of the API.
`--metrics-bind` moves it to a separate address. The main deployment flags are
in [Deploying the API Server](../deploying-the-api-server/). All flags are in
the [CLI Reference](../../../reference/cli/).

`--require-signatures` (and the optional `--verification-org-id <UUID>`) makes
the server verify the signature of each package when it loads it, and refuse
a package that fails. For the operator setup, see
[Require Signed Packages](../require-signed-packages/).

`DELETE /v1/tenants/{name}` removes a tenant in five steps:

1. It revokes the keys of the tenant.
2. It removes the tenant runner.
3. It removes the cached tenant database.
4. It removes the compiler, the agents and the fleet rows of the tenant.
5. It drops the schema.

`--tenant-deletion-drain-timeout-s` limits how long the server waits
for running work in the second step.

## Observability

`cloacina-server` and `cloacina-compiler` serve Prometheus metrics at
`GET /metrics`. The [Metrics Catalog](../../../reference/metrics-catalog/)
lists all `cloacina_*` and `cloacina_compiler_*` metrics, with PromQL examples.

Useful metrics of the compiler:

- `cloacina_compiler_builds_total{status}`: a counter of build results.
- `cloacina_compiler_queue_depth{state="queued"|"building"}`: a gauge that the
  compiler reads from the database, so it stays correct after a crash.
- `cloacina_compiler_sweep_resets_total`: stale builds that the sweeper set
  back to `pending`. If this count goes up all the time, compilers crash or
  builds hang.

## Procedure: a build does not finish

1. Find the package. Its ID is in the upload response. `cloacinactl workflow
   list` shows only built packages. For a row that is `pending` or `failed`,
   use `cloacinactl package versions <name>`.

2. Inspect the package with `cloacinactl package inspect <id>`. The output
   shows `build_status` and `build_error`. The command reads
   `/v1/tenants/{tenant}/workflows/{id}`, which also returns a package with no
   successful build.

3. If `build_status = building`, a compiler claimed the row and builds it.
   Read the logs of `cloacina-compiler`. If that compiler stopped, the sweeper
   sets the row back to `pending` after `--stale-threshold-s` seconds. Another
   compiler then claims it at its next poll.

4. If `build_status = failed`, read `build_error`. It holds the last 64 KiB of
   the build output. The version that was active before the upload stays in
   service: a failed build does not replace it. Fix the package, give it a new
   version number and upload it. There is no retry command: a new upload is
   the retry. `cloacinactl package versions <name>` shows each row and which
   one is active.

5. If `build_status = pending` does not change, no compiler runs, or all
   compilers build other packages. Run `cloacinactl compiler status` on each
   replica. The `pending` and `building` counts give the queue depth. If
   `pending` is above 0 and no row is `building`, no compiler runs.

## References

- [Run cloacina-compiler in Production](../running-the-compiler/): the threat model and vendored crates.
- [Deploying the API Server](../deploying-the-api-server/): deploy the server.
- [Deploying to Kubernetes (Helm)](../deploying-to-kubernetes/): install with the chart.
- [Metrics Catalog](../../../reference/metrics-catalog/): all `cloacina_*` and `cloacina_compiler_*` metrics.
- **ADR-0004**: Compiler Service Architecture.
