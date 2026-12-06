---
title: "How to Run `cloacina-compiler` in Production"
description: "Deployment posture for the cloacina-compiler service: threat model, mitigations, vendor curation, audit reading."
sidebar:
  order: 28
  label: "Run cloacina-compiler in Production"
---

This page tells you how to operate the `cloacina-compiler` service. The
compiler claims pending build rows from the database, compiles them into
libraries, and writes them back for the runners to load. For a Python
package, it vendors the dependencies of the lock file.

The server and the compiler work together only through the shared database.
In `workflow_packages`, `build_status` goes `pending` → `building` →
`success` or `failed`. A sweeper sets a `building` row back to `pending` when
its heartbeats stop. Two compilers never claim the same row, so you can add
replicas.

For all flags, see the [compiler flag reference](../../../reference/compiler-flags/).
To use `cloacinactl package build` and `pack` on a laptop or in continuous
integration (CI), see [Creating Your First Package](../creating-your-first-package/).

## Start the compiler

The compiler needs `cargo` and `rustc` on `PATH`. The server does not: it
loads each package from what the compiler stored in the database.

1. Start the server and the compiler with the same database URL:

   ```bash
   cloacinactl server start --bind 127.0.0.1:8080 --database-url "$DATABASE_URL"
   cloacinactl compiler start --bind 127.0.0.1:9000 --database-url "$DATABASE_URL"
   ```

2. Check the compiler:

   ```bash
   cloacinactl compiler status  # queue depth and the last builds
   cloacinactl compiler health  # exit 0 if up, 2 if not
   ```

With Docker Compose, `deploy/docker-compose/cloacina.yml` starts PostgreSQL,
the server and the compiler. `deploy/docker-compose/cloacina-sqlite.yml`
uses one SQLite file, for a demonstration on one machine only. On Kubernetes,
see [Deploying to Kubernetes](../deploying-to-kubernetes/).

The release image `ghcr.io/colliery-io/cloacina-compiler` holds the Rust
toolchain, the `wasm32-wasip2` and `wasm32-wasip3` targets, the C build chain, `uv` and
`python3`. `docker/Dockerfile.compiler` is a development image with the
Cloacina source for `--dev-workspace`. With `--dev-workspace` the compiler
builds a package, and each provider that it carries, against the
crates of that source in place of those of crates.io.

## Threat model

:::caution
A malicious `build.rs` in a package runs code on the compiler host.
:::

The compiler runs `cargo build` on source that an attacker can supply. A build
script can read the files that the compiler can read. It can connect to the
endpoints that the compiler can reach. It can use the resources that the
kernel does not limit.

The tenant is the isolation boundary of Cloacina. Run one compiler for each
tenant (`--tenant-schema`), so that the builds of tenants never mix.

Each child process of a build gets a cleared environment, the `setrlimit`
limits and a wall-clock time limit. The child processes are `cargo fetch`, the
build, the steps that pack providers, `uv` and the describe child.

- Each child keeps only `PATH`, `HOME`, `CARGO_HOME`, `RUSTUP_HOME`,
  `RUSTUP_TOOLCHAIN`, `TMPDIR`, `TERM` and `CARGO_PROFILE_DEV_DEBUG`.
- `cargo fetch` and `cargo metadata` also keep these variables:
  `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY`, `ALL_PROXY` (and lower case),
  `SSL_CERT_FILE`, `SSL_CERT_DIR`, `CARGO_HTTP_PROXY`,
  `CARGO_HTTP_CAINFO`, `CARGO_HTTP_TIMEOUT`, `CARGO_HTTP_MULTIPLEXING`,
  `CARGO_NET_RETRY`, `CARGO_NET_GIT_FETCH_WITH_CLI`, `CARGO_NET_OFFLINE` and
  `CARGO_REGISTRIES_CRATES_IO_PROTOCOL`.
- Put other cargo settings, registry credentials too, in the files of the
  cargo home.

There is no process sandbox for each build. The operator tasks below limit
*what* a build can resolve and *how much* it can use.

## Operator tasks

### 1. Run under a dedicated user with no privileges

Create a `cloacina-compiler` system user with no shell, no sudo, and no
membership in groups that give file or service access. The compiler needs
read and write access to its `--home` and its `--cargo-target-dir`, and read
access to the `--vendor-dir`.

Give it the [build role](#the-build-role-of-a-tenant) of its tenant
(`<tenant>$build`, or `public$build`), with `--tenant-schema <tenant>`. For a
compiler that you run yourself, set a password with `ALTER ROLE "<tenant>$build" WITH PASSWORD '…'`.

:::caution
Do not give the compiler the admin database role of the server. A build does
not get `DATABASE_URL`, but build code runs with the user ID of the compiler.
On Linux it can read the command line and the environment of the compiler
through `/proc`. With the admin role, it would get admin database access to
each tenant.
:::

### 2. No outbound network other than the vendor folder

`--frozen --offline` is the default of the binary. Cargo fails at once on a
dependency that is not in the vendor folder. `--cargo-flag` adds to the
default list (`build --release --lib --frozen --offline`).
`--cargo-flags-replace` replaces the full list, and the list must start with
the cargo subcommand. You cannot use the two flags together.

Without `--frozen` or `--offline`, `cargo fetch` first downloads the
dependencies. Then the compile runs with `--offline` added. The Helm chart
replaces the flags with `build --lib`, so a chart deployment builds this way.

`--offline` does not stop a build script, a proc-macro or the manifest binary
of a provider from opening a connection. The steps that pack providers run
their own cargo commands without these flags. So the firewall is the control:

- Drop outbound connections from the `cloacina-compiler` user. On Kubernetes,
  give the compiler pods an egress NetworkPolicy.
- For online builds, allow only the registry hosts.

Python builds download wheels unless the compiler runs with
`--python-offline`: see
[What the compiler downloads](#what-the-compiler-downloads-and-from-where).

### 3. Set `--build-timeout-s`

The default is 600 s. A small package (about 50 dependency crates) needs
about 300 s. A large package with a cold cache can need 900 s or more.

The compiler kills a build that passes the time limit (SIGKILL). The heartbeat
of the row stops, and the sweeper sets the row back to `pending`. If a newer
version replaced the row during its build, the row becomes `skipped`. Before
you raise the limit, find out why a package needs more than 600 s.

### 4. Set `--build-rlimit-*`

On Linux, the kernel enforces four limits: `--build-rlimit-cpu` (default: the
build timeout), `--build-rlimit-mem` (virtual address space, default `4G`),
`--build-rlimit-files` (default `1024`) and `--build-rlimit-procs` (default
`256`).

If a known good package fails, and the audit log shows `exit_signal`
`SIGKILL` or `SIGSEGV`, raise `-mem` first. If builds hang on a host with
many cores, raise `-procs`. There is no "off" value: give a large value, for
example `u64::MAX`.

`--build-rlimit-mem` limits the address space of each process of a build. It
does not limit the memory that the build uses. `rustc` maps the library file
of each dependency into its address space. When one `rustc` needs more than
the limit, the build fails with this error, and with no signal:

```text
error[E0786]: found invalid metadata files for crate `tokio_util`
  = note: failed to mmap file '.../libtokio_util-....rlib': Cannot allocate memory (os error 12)
```

Raise `--build-rlimit-mem` when a build fails in this way. A package with a
provider that has many large dependencies needs more than the default of
`4G`. The providers `cloacina-provider-glue` and `cloacina-provider-iceberg`
are examples: each one compiles the crate `aws-sdk-glue`. In a release build
on macOS (arm64), the `rustc` of that crate had 3.8 GiB of resident memory at
its peak. A process needs more address space than resident memory. For such
a package, set `8G`.

The compiler of a tenant gets the limit from
`CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM` of the server (the chart value
`fleet.compiler.buildRlimitMem`). The memory limit of its container is a
different setting: `CLOACINA_TENANT_COMPILER_MEMORY_LIMIT`, default `4Gi`
(`fleet.compiler.resources.limits.memory`). The container must have memory
for the largest `rustc` and for the other jobs of cargo: for the package
above, set `6Gi`.

### 5. Curate the vendor folder

The compiler reads cargo dependencies from `--vendor-dir`
(`CLOACINA_COMPILER_VENDOR_DIR`). Without it, cargo uses `~/.cargo`.
The vendor folder is the list of crates that packages can resolve under
`--offline`.

1. Clone a source tree that lists each crate that you allow. This is usually
   the Cloacina source tree and the internal crates that your authors share.
2. Run `cargo vendor` into the vendor folder:

   ```bash
   cargo vendor --locked /var/lib/cloacina-compiler/cargo/registry
   ```

3. Copy the `.cargo/config.toml` snippet that the command prints into
   `<vendor-dir>/config.toml`.
4. Start the compiler with the folder:

   ```bash
   cloacina-compiler --vendor-dir /var/lib/cloacina-compiler/cargo --database-url "$DATABASE_URL"
   ```

To add an internal crate, run `cargo vendor` again on the union of the two
source trees. Then replace the vendor folder and restart the compiler.

## The schema check at start

The compiler runs no migration. Only the server migrates. At start the
compiler reads its schema:

- If the schema has some migrations of the compiler binary missing, the
  compiler logs `waiting for the server to migrate the schema` every 30
  seconds. After 10 minutes it exits with an error.
- If a release more than one minor ahead of the compiler last migrated the
  schema, the compiler exits at once.

See [The database schema](../../../reference/compatibility-promise/#the-database-schema).

## How many compilers a deployment runs

A compiler serves one schema. A deployment runs **one compiler for each
tenant, `public` included**. The server can make these compilers for you, or
you can deploy each one with `--tenant-schema`. A package published to a
tenant with no compiler stays `pending`, for a Rust package and for a Python
package.

### Compilers the server makes

With a fleet actuator (`CLOACINA_FLEET_ACTUATOR=kubernetes` or `docker`) and
`CLOACINA_TENANT_COMPILERS=true`, the server runs the tenant compilers
itself. With `fleet.actuator=kubernetes`, the Helm chart sets both, and
renders no compiler of its own. `public` gets its compiler in
`cloacina-tenant-public`, as each tenant does. The settings are the
`CLOACINA_TENANT_COMPILER_*` variables (chart: `fleet.compiler.*`): see
[Environment Variables](../../../reference/environment-variables/). The server
stops at start, with a message that names the variable, if it cannot use a
value.

At each tick of the fleet loop (`CLOACINA_AUTOSCALE_INTERVAL_S`, default
30 s), the server reads the `pending` and `building` rows of each tenant:

| The build queue of the tenant | The compiler of the tenant |
|---|---|
| has a `pending` or `building` package | the server creates it if there is none, at 1 replica |
| is empty, for less than the cooldown | stays as it is |
| is empty for the cooldown (`CLOACINA_TENANT_COMPILER_COOLDOWN_S`, default 300 s) | the server sets it to 0 replicas |
| never held a package | does not exist |

A tenant has at most one compiler. The server calculates the state from the
queue at each tick, so any replica can lead a tick. When you remove a tenant,
the server deletes its compiler, its NetworkPolicy and its cache claim.

On Kubernetes, the compiler is a Deployment `cloacina-compiler` in
`cloacina-tenant-<tenant>`, next to the agents. With the Docker actuator, it
is one container with the labels `cloacina.compiler=true`,
`cloacina.compiler-tenant=<tenant>` and
`cloacina.compiler-credential=build-role`. The Docker container has no
hardening, no NetworkPolicy and no cache between starts.

**The cache claim.** A hardened tenant compiler mounts a
PersistentVolumeClaim `cloacina-compiler-cache` at `/var/cloacina/cache`. It
holds the cargo home, the target folder and the `uv` cache.

- The server keeps the claim at 0 replicas, and deletes it with the tenant.
  Only the first start on a claim is a cold start.
- The server does not change a claim that exists. A new size or class applies
  after you delete the old claim.
- Nothing prunes the claim. A full claim fails a build with no space left.
- The pod sets `fsGroup` `10001`. Most block storage applies it; some NFS
  drivers do not.
- With no claim, the caches are `emptyDir` volumes, and each start from 0
  replicas is a cold start.

**The pod.** With `hardened` (the default), the pod runs as uid and gid
`10001`. It has a read-only root filesystem, no capabilities and no
ServiceAccount token. The home (`homeSize`, default 4 GiB) and `/tmp` are
`emptyDir` volumes. Uid `10001` must be able to read the toolchain of the
image. Use `hardened=false` only for a development image that carries its
caches.

**The database URL.** The server writes the URL into a Secret
`cloacina-compiler-db` in the namespace of the tenant. The pod reads it as
`DATABASE_URL`.

- Its user is the build role of the tenant, with a password that the server
  set for this start.
- The host, port, database and parameters come from
  `CLOACINA_TENANT_COMPILER_DATABASE_URL`, or from the URL of the server.
- The host must resolve from the tenant namespaces. Use a full Service name
  (`<service>.<namespace>.svc.cluster.local`).
- A Python index URL is a second key of the Secret, `python-index-url`.
- The server writes the Secret only when the compiler starts. A changed host
  or index URL gets to a compiler at its next start.

When the unpack limit (`CLOACINA_MAX_UNPACKED_BYTES`) of the server is not the
default, the server also gives it to each tenant compiler.

### The build role of a tenant

Each tenant has a second PostgreSQL role, for builds only: `<tenant>$build`,
in lower case (`public$build` for `public`). A tenant name cannot hold `$`,
so no tenant role has that name. A name longer than 57 characters becomes its
first 40 characters, `$build$` and 16 hex digits of its SHA-256. The server
makes the role, and it has these rights and no others:

| Table, in the own schema of the tenant | Rights |
|---|---|
| `workflow_packages` | `SELECT`, `UPDATE` |
| `workflow_registry` | `SELECT` |
| `package_providers` | `SELECT`, `INSERT`, `DELETE` |
| `package_artifacts` | `SELECT`, `INSERT`, `DELETE` |
| `__diesel_schema_migrations` | `SELECT` |
| `cloacina_schema_release` | `SELECT` |

The role also has `USAGE` on the schema. The last two tables are for the
schema check at start. The role has no right on another schema, on any table
of `public`, or to create a table. `public$build` has these tables of
`public` and nothing else there.

- **When the server makes it.** At tenant create; for each tenant at each
  server start, after the migrations of the tenant; and `public$build` at each
  server start. Each time it holds the migration lock.
- **Grants after a migration.** The server gives the grants again after each
  migration of the tenant schema.
- **The password.** The role has no password, so no one can log in. The
  server sets a random password each time it starts the compiler of the
  tenant. It writes the URL only into the Secret (Kubernetes) or the
  environment of the container (Docker), and keeps no copy. While the
  compiler runs, the server does not write the Secret again, so a pod that
  restarts reads a password that still works.
- **Rotation.** At each start of the compiler, so after each scale to zero. To
  rotate now, scale the `cloacina-compiler` Deployment of the tenant to 0.
- **After an upgrade.** The server replaces a tenant compiler that an older
  server made, at the first tick with work. A build in progress stops, and
  the sweeper puts it back in the queue.
- **The own role of the tenant.** Tenant create also makes the tenant role.
  The server gives its password back one time, stores it nowhere and does not
  use it.
- **What the database user of the server needs.** `CREATEROLE`, and the
  ownership of the tenant tables. On PostgreSQL 16, a role with `CREATEROLE`
  can set the password only of the roles that it made.

### The network policy

With `CLOACINA_FLEET_NETWORK_POLICY` on (the default), the server writes a
NetworkPolicy `cloacina-compiler` for the compiler pods:

- No ingress. Egress to cluster DNS, and to what the agent policy of the
  tenant allows.
- Egress to the database: TCP on the port of the database URL, to the blocks
  in `CLOACINA_TENANT_COMPILER_DATABASE_CIDRS`. When that list is empty, the
  egress goes to all destinations.
- Egress for crates, by `CLOACINA_TENANT_COMPILER_EGRESS`:
  - `internet` (the default): TCP 443 to each public IPv4 address. The rule
    leaves out `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
    `100.64.0.0/10` and `169.254.0.0/16`. So it opens no path to the cluster,
    the nodes or a cloud metadata address.
  - `all`: all destinations and ports.
  - `none`: nothing more.
- Egress on all ports to each block in `CLOACINA_TENANT_COMPILER_EGRESS_CIDRS`:
  a registry mirror, a git host, a proxy.

For an install with no route to a registry:

1. Set `egress` to `none`.
2. Leave `cargoFlags` empty.
3. Set `vendorDir` to a vendored cargo home in the compiler image.

If you have a mirror in the network, put its CIDR in `egressCidrs` instead.

## The describe step

After a build, the compiler stores the metadata of the package as one JSON
document in `workflow_packages.metadata_document`. The document holds the
tasks, workflows, triggers, reactors, graphs and providers of the package. It
also lists the parts of the package that would run tenant code in the process
that loads it. A server without single trust refuses such a package at load.

To read the metadata, the compiler must run the code of the package. The
compiler process does not do this. It starts itself again in describe mode,
as a child:

```
cloacina-compiler describe --library <file> --out <file>
cloacina-compiler describe --python-archive <file> [--vendored-set <file>]
  [--providers-dir <dir>] --out <file>
```

- The child gets the cleared environment (no `DATABASE_URL`), its own process
  group and the `--build-rlimit-*` limits. Its time limit is
  `--describe-timeout-s` (120 s by default).
- The child imports a Python package with the dependencies of the platform of
  the compiler. A compiler that vendors must have its own platform in
  `--python-platform`.
- The compiler binary links the Python interpreter. The host needs the Python
  shared library of `--python-version` (`libpython3.11` on Debian 12).

A describe that fails, or that passes its time limit, fails the build. The
reason goes in `build_error`, and the compiler does not try it again.

**Packages with no document.** At each sweep tick, the compiler describes up
to five packages that an earlier version built, from their stored build. The
package stays in service. If the describe fails, the package keeps
`build_status` `success`, and `describe_error` holds the reason. To get a
document, publish a changed archive. The `/v1/status` of the compiler reports
the count as `undescribed`.

## Python packages: vendoring dependencies

A Python package has nothing to compile. Its build step is its dependencies:

| The package has | The compiler |
|---|---|
| a `vendor/` folder | uses the package as it is, and downloads nothing. |
| no `vendor/`, and no dependencies in `pyproject.toml` | does nothing. |
| no `vendor/`, dependencies, and a `requirements.lock` | installs the wheels that the lock names, for each platform of its settings, and stores one set for each platform. |
| no `vendor/`, dependencies, and no `requirements.lock` | fails the build. What runs is what the publisher locked with `cloacinactl package build`. |

A server or an agent that loads the package gets the set of its own platform,
and unpacks it into `vendor/<platform>/`. The compiler does not change the
uploaded archive.

For each platform, the compiler runs:

```
uv pip install --requirement requirements.lock --target <folder>
  --python-platform <platform> --python-version <version>
  --only-binary :all: --require-hashes --no-deps --link-mode copy
  --no-config --no-python-downloads
```

- **Wheels only.** A dependency with no wheel for the platform fails the
  build. `uv` builds no source distribution, so no code of a dependency runs
  in the compiler.
- **Exactly what the lock names.** `--no-deps` installs the pins and nothing
  else. `--require-hashes` refuses a wheel whose hash is not in the lock file.
- **The compiler checks the lock file first.** It accepts pinned versions
  (`name==version`) with `--hash` lines, environment markers and comments. An
  option line (`-r`, `--index-url`, …), a URL or a path fails the build.
- **`--no-config`.** A `uv.toml` or a `[tool.uv]` table in the package does
  not change the index.
- **`uv` is a build child.** It also keeps the proxy and certificate
  variables. `uv` needs a Python interpreter on the machine.
- If a loader would refuse a set for its size, the build fails.

Set `--python-platform` (default `aarch64-linux` and `x86_64-linux`) and
`--python-version` (default `3.11`) to the platforms and the Python of your
servers and agents. Give an index URL that holds a password in
`CLOACINA_COMPILER_PYTHON_INDEX_URL`, not in the flag. For the other settings,
see the [compiler flags](../../../reference/compiler-flags/#cloacina-compiler--python-platform).

### What the compiler downloads, and from where

With the default settings, a Python build opens HTTPS connections to the
package index and its file host (for PyPI, `pypi.org` and
`files.pythonhosted.org`). It sends credentials only when the operator set
them: in the index URL, or in the `.netrc` file of the user of the compiler.
If you limit the egress of the compiler, do one of these:

- Allow TCP 443 to the index and its file host.
- Point `--python-index-url` at a mirror in your network.
- Run with `--python-offline`, and put the wheels in the image.

### A compiler image that carries the wheels

1. Write the stack as a `pyproject.toml` and lock it:

   ```bash
   uv pip compile pyproject.toml --universal --python-version 3.11 \
     --generate-hashes --output-file stack.lock
   ```

2. Build an image on top of the compiler image. A first stage downloads the
   wheels of the lock for the two Linux architectures:

   ```dockerfile
   FROM python:3.11-slim AS wheels
   COPY stack.lock /stack.lock
   RUN for arch in x86_64 aarch64; do \
         pip download --no-deps --only-binary :all: --require-hashes \
           --python-version 3.11 --implementation cp \
           --abi cp311 --abi abi3 --abi none \
           --platform manylinux_2_28_$arch \
           --platform manylinux_2_17_$arch \
           --platform manylinux2014_$arch \
           -r /stack.lock -d /wheels || exit 1; \
       done

   FROM <your cloacina-compiler image>
   COPY --from=wheels /wheels /opt/cloacina/wheels
   ```

3. Start the compiler with the folder and no network for Python builds:

   ```bash
   cloacina-compiler --python-wheel-dir /opt/cloacina/wheels --python-offline \
     --python-uv-cache-dir /tmp/uv-cache
   ```

   With the chart: `compiler.python.wheelDir=/opt/cloacina/wheels` and
   `compiler.python.offline=true`.

4. Give `stack.lock` to the teams. A lock file that pins a version that is not
   in the folder fails the build, and the error names the distribution.

A wheel folder without `--python-offline` adds to the index: `uv` still reads
the index.

### Python in the compilers the server makes

A tenant compiler gets the `CLOACINA_TENANT_COMPILER_PYTHON_*` settings of the
server as its `CLOACINA_COMPILER_PYTHON_*` variables. All tenant compilers get
the same settings. The image must hold `uv` and `python3`. To check an image
of your own:

```bash
docker run --rm --entrypoint uv <image> --version
docker run --rm --entrypoint python3 <image> --version
```

With `fleet.compiler.egress` set to `none`, a Python build needs
`python.offline=true` and an image that carries the wheels. The `internet`
rule leaves out an index at a private address: put its CIDR in
`fleet.compiler.egressCidrs`. The server writes the index URL into the
Secret, and into no pod spec and no log.

**The space.** The build folder is in the home (`homeSize`, default 4 GiB).
A set of 286 MiB unpacked for the two default platforms needs about 0.75 GiB
of the home at its peak. Kubernetes evicts a pod that writes past a size
limit, and the next build fails in the same way. For larger sets, raise
`homeSize` and `python.cacheSize`, or vendor for fewer platforms.

## Procedure: a build does not finish

1. Find the package ID in the upload response, or run
   `cloacinactl package versions <name>`. `cloacinactl workflow list` shows
   only built packages.
2. Run `cloacinactl package inspect <id>`. The output shows `build_status` and
   `build_error`.
3. If `build_status` is `building`, read the logs of the compiler. If that
   compiler stopped, the sweeper sets the row back to `pending` after
   `--stale-threshold-s` seconds.
4. If `build_status` is `failed`, read `build_error`. It holds the last 64 KiB
   of the build output. The version that was active before stays in service.
   Fix the package, give it a new version number and upload it. A new upload
   is the retry.
5. If `build_status` stays `pending`, run `cloacinactl compiler status` on
   each replica. If `pending` is above 0 and no row is `building`, no
   compiler runs.

## Audit events: what to grep

The compiler writes two structured events for each build:

- **`compiler.build.started`**: after it unpacks the source and calculates the
  content hashes, just before cargo starts. Fields: `build_claim_id`,
  `package_name`, `package_version`, `cargo_toml_hash` (or `<absent>`),
  `cargo_lock_hash` (or `<none>`) and `compiler_instance_id`. The compiler
  writes its instance ID on the `cloacina-compiler starting` log line.
- **`compiler.build.finished`**: one time for each build. It has the same
  fields, and also `outcome` (`success`, `failed` or `timeout_killed`),
  `exit_status`, `exit_signal`, `wall_clock_ms`, `failure_reason` and
  `sandbox_level` (always `none`).

The log file is `<home>/logs/compiler.<date>.log`, one file each day, as text
lines with `key=value` fields. A text value has quotes
(`event_type="compiler.build.finished"`). A UUID or an outcome has none.

```bash
# All lines of one build
grep 'build_claim_id=<uuid>' ~/.cloacina/logs/compiler.*.log

# Kills by a signal, for example an rlimit
grep 'event_type="compiler.build.finished"' ~/.cloacina/logs/compiler.*.log \
  | grep 'outcome=failed' \
  | grep -E 'exit_signal="(SIGKILL|SIGSEGV|SIGABRT)"'
```

A kill by an rlimit has `outcome=failed` and an `exit_signal`. There is no
separate outcome for it, because a rule on the signal alone is not reliable
across kernels.

## Observability

The compiler serves `/health`, `/v1/status` and `/metrics` on `--bind`
(default `127.0.0.1:9000`), or `/metrics` on `--metrics-bind`. The
[Metrics Catalog](../../../reference/metrics-catalog/#compiler-metrics) lists
the metrics. If `cloacina_compiler_sweep_resets_total` goes up all the time,
compilers crash or builds hang. `--log-retention-days` sets how many daily
log files the compiler keeps (default 14; `0` keeps all).
