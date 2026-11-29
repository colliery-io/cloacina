---
title: "How to Run `cloacina-compiler` in Production"
description: "Deployment posture for the cloacina-compiler service: threat model, mitigations, vendor curation, audit reading."
sidebar:
  order: 28
  label: "Run cloacina-compiler in Production"
---

This page tells you how to operate the `cloacina-compiler` service. The
compiler claims pending build rows from the database. It compiles the package
source of users into `.so` or `.dylib` libraries, and writes them back for
the runners to load. For a Python package, it vendors the dependencies of the
lock file of the package: see
[Python packages](#python-packages-vendoring-dependencies). For each package,
it reads the metadata in a child process and stores it as one document: see
[The describe step](#the-describe-step).

This page is about the **service**. To use `cloacinactl package build` and
`pack` on a laptop or in continuous integration (CI), see
[Use cloacina-compiler Locally](../use-cloacina-compiler-locally/).

## Threat model

:::caution
A malicious `build.rs` in a package runs code on the compiler host.
:::

The compiler runs `cargo build` on source that an attacker can supply. Cargo
runs `build.rs` as part of that build. Anything that `build.rs` can do occurs
on your infrastructure. It can read the files that the compiler can read. It
can connect to the endpoints that the compiler can reach. It can use the
resources that the kernel does not limit.

The tenant is the isolation boundary of Cloacina. Run one compiler for each
tenant (`--tenant-schema`). The source, the build logs and the libraries of
one tenant then never mix with those of another. Size the deployment so that
a hostile build uses only the compiler of its own tenant.

In a compiler, each child process of a build gets a cleared environment, the
kernel `setrlimit` limits (see below) and a wall-clock time limit. The child
processes are `cargo fetch`, the build, the steps that pack providers (`cargo
metadata`, the build of the provider crate and its manifest binary), and the
describe child.

- Each child keeps only `PATH`, `HOME`, `CARGO_HOME`, `RUSTUP_HOME`,
  `RUSTUP_TOOLCHAIN`, `TMPDIR`, `TERM` and `CARGO_PROFILE_DEV_DEBUG`.
- `cargo fetch` and `cargo metadata` also keep the proxy variables
  (`HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY`, `ALL_PROXY` and their lower-case
  forms), `SSL_CERT_FILE`, `SSL_CERT_DIR`, `CARGO_HTTP_PROXY`,
  `CARGO_HTTP_CAINFO`, `CARGO_HTTP_TIMEOUT`, `CARGO_HTTP_MULTIPLEXING`,
  `CARGO_NET_RETRY`, `CARGO_NET_GIT_FETCH_WITH_CLI`, `CARGO_NET_OFFLINE` and
  `CARGO_REGISTRIES_CRATES_IO_PROTOCOL`.
- Put other cargo settings, registry credentials too, in the files of the
  cargo home.

There is no process sandbox for each build. The operator tasks below limit
*what* a build can resolve and *how much* it can use.

## Operator tasks

The compiler trusts the configuration of the operator over the source of the
publisher. Do these five things correctly.

### 1. Run under a dedicated user with no privileges

Create a `cloacina-compiler` system user with no shell, no sudo, and no
membership in groups that give file or service access. The compiler needs:

- Read and write access to its `--home` folder (logs, build files).
- Read and write access to its `--cargo-target-dir` (the shared target cache,
  if set).
- Read access to the `--vendor-dir` (the curated `CARGO_HOME`).
- A database role with the rights of a build, **and no more**. In the schema
  that it serves, the role needs:
  - `SELECT, UPDATE` on `workflow_packages`;
  - `SELECT` on `workflow_registry`;
  - `SELECT, INSERT, DELETE` on `package_providers` and `package_artifacts`;
  - `SELECT` on `__diesel_schema_migrations` and `cloacina_schema_release`;
  - `USAGE` on the schema.

The server makes such a role for each tenant and for `public`:
`<tenant>$build` and `public$build`, with no password (see
[The build role](#the-build-role-of-a-tenant)). For a compiler that you run
yourself, set a password with `ALTER ROLE "<tenant>$build" WITH PASSWORD '…'`.
Run a compiler with a build role with `--tenant-schema <tenant>`
(`--tenant-schema public` for `public`).

:::caution
Do not give the compiler the admin database role of the server. A build does
not get `DATABASE_URL`, but build code runs with the user ID of the compiler.
On Linux it can read the command line and the environment of the compiler
through `/proc`. With the admin role, it would get admin database access to
each tenant.
:::

### 2. No outbound network other than the vendor folder

`--frozen --offline` is the default of the binary. The cargo process fails at
once on a dependency that is not in the vendor folder.

Without `--frozen` or `--offline`, the compiler builds in two phases. First
`cargo fetch` resolves and downloads the dependencies. Then the compile runs
with `--offline` added. The default `compiler.extraArgs` of the Helm chart
replace the flags with `build --lib`, so a chart deployment builds this way.

`--offline` stops cargo from downloads. It does not stop a build script, a
proc-macro or the manifest binary of a provider from opening a connection.
The steps that pack providers run their own cargo commands without these flags. So the
firewall is the control:

- Drop outbound connections from the `cloacina-compiler` user. On Kubernetes,
  give the compiler pods an egress NetworkPolicy.
- For online builds, allow only the registry hosts.

Python builds download wheels unless the compiler runs with
`--python-offline`: see
[What the compiler downloads, and from where](#what-the-compiler-downloads-and-from-where).

### 3. Set `--build-timeout-s`

The default is 600 s. Tune it for your packages:

- Small packages (1 or 2 crates, about 50 dependency crates): 300 s is
  enough.
- Large packages (a cargo workspace of many members, large proc-macro chains): a
  build with a cold cache can need 900 s or more.

The compiler kills a build that passes the time limit (SIGKILL). The heartbeat
of the row stops, and the stale-build sweeper sets the row back to `pending`.
The build can then run again. If a newer version replaced the row during
its build, the row becomes `skipped`, and the build does not run again.
Before you raise the limit, find out why a package needs more than 600 s.

### 4. Set `--build-rlimit-*`

Four limits that the kernel enforces, on Linux only. The defaults are
conservative. Tune them for your packages.

| Flag | Default | What it limits |
|---|---|---|
| `--build-rlimit-cpu` | `--build-timeout-s` (600 s) | CPU seconds. It follows the wall-clock limit as a generous upper bound. |
| `--build-rlimit-mem` | `4G` | Virtual address space, in bytes. Accepts the suffixes `K`, `M` and `G`. |
| `--build-rlimit-files` | `1024` | Open file descriptors. |
| `--build-rlimit-procs` | `256` | User processes (a limit for fork bombs). |

**Tuning notes:**

- **Memory:** a release build of crates with many generics can use more than
  4 GiB. If a known good package fails with no clear reason, and the audit
  log shows `exit_signal` `SIGKILL` or `SIGSEGV`, raise `-mem` first.
- **Processes:** a parallel cargo build on many cores starts hundreds of
  `rustc` processes. If builds hang on a `-j32` host, raise this limit.
- **No "off" value.** To remove a limit, give a large value. On most systems
  the kernel maximum is `RLIM_INFINITY` (`u64::MAX`). There is no
  `--build-rlimit-mem=none`.

### 5. Curate the vendor folder

The compiler reads cargo dependencies from `--vendor-dir` (env
`CLOACINA_COMPILER_VENDOR_DIR`). When it is not set, cargo uses `~/.cargo`.
The operator fills the folder with `cargo vendor`; see the next section.

## The `cargo vendor` procedure

The vendor folder of the operator is the list of crates that packages can
resolve under `--offline`. Curate it with care.

1. **Start with a known good source tree** that lists each crate that you
   allow. This is usually the Cloacina source tree and the internal workflow
   crates that your authors share:

   ```bash
   git clone https://github.com/colliery-io/cloacina /tmp/cloacina
   cd /tmp/cloacina
   ```

2. **Run `cargo vendor`** into the vendor folder of the compiler:

   ```bash
   cargo vendor --locked /var/lib/cloacina-compiler/cargo/registry
   ```

   This fills `<vendor-dir>/registry/{cache,src}` with each dependency that
   `Cargo.lock` names. The command prints a `.cargo/config.toml` snippet that
   tells cargo to use the vendored sources. Copy it into
   `<vendor-dir>/config.toml`.

3. **Point the compiler at the folder:**

   ```bash
   cloacina-compiler \
     --vendor-dir /var/lib/cloacina-compiler/cargo \
     --database-url postgres://cloacina_compiler:...@db/cloacina
   ```

   Or with environment variables:

   ```bash
   export CLOACINA_COMPILER_VENDOR_DIR=/var/lib/cloacina-compiler/cargo
   export CLOACINA_COMPILER_BUILD_TIMEOUT_S=600
   cloacina-compiler --database-url $DATABASE_URL
   ```

4. **To add an internal crate,** vendor it into a second source tree. Run
   `cargo vendor` again on the union of the two trees. Replace the vendor
   folder of the compiler, and restart the compiler.

## The schema check at start

The compiler runs no migration, with or without `--tenant-schema`. Only the
server migrates. At start the compiler reads its schema:

- If the schema has each migration of the binary of the compiler, the
  compiler starts.
- If the schema does not have some migrations, the compiler waits. This
  occurs when the server has not migrated the schema yet, or when the server
  is older. Every 30 seconds the compiler logs `waiting for the server to
  migrate the schema` with both releases. After 10 minutes it exits with an
  error. A compiler that starts before the server, or that you upgrade before
  the server, changes no schema.
- If a release more than one minor ahead of the compiler last migrated the
  schema, the compiler exits at once. The error names both releases.

See [Schema versions](../production-deployment/#schema-versions).

## How many compilers a deployment runs

A compiler serves one schema. A deployment runs **one compiler for each
tenant, `public` included**. The server can make these compilers for you
(below), or you can deploy each one with `--tenant-schema`.

Without the compilers of the server, the compiler of `public` is the Helm
chart's `compiler.enabled=true`, or your own process, and it runs all the
time.

A package published to a tenant with no compiler stays `pending`. This is
true for a Rust package and a Python package, because the compiler completes
each package. It runs no cargo for a Python package.

### Compilers the server makes

With a fleet actuator (`CLOACINA_FLEET_ACTUATOR=kubernetes` or `docker`) and
`CLOACINA_TENANT_COMPILERS=true`, the server runs the tenant compilers
itself. With `fleet.actuator=kubernetes`, the Helm chart sets both
(`fleet.compiler.enabled` is `true` by default). When you create a tenant,
you do no step. `public` is a tenant like the others. The server makes its
compiler in the same way, in `cloacina-tenant-public`, and the chart then
renders no compiler of its own.

At each tick of the fleet loop (`CLOACINA_AUTOSCALE_INTERVAL_S`, default
30 s), the server reads the build queue of each tenant schema. These are the
`pending` and `building` rows of `workflow_packages`, which the compiler
claims.

| The queue of the tenant | The compiler of the tenant |
|---|---|
| has a `pending` or `building` package | the server creates it if there is none, and sets it to 1 replica |
| is empty, and the last build ended or failed less than the cooldown ago | stays as it is |
| has been empty for the cooldown (`CLOACINA_TENANT_COMPILER_COOLDOWN_S`, default 300 s) | the server sets it to 0 replicas |
| never held a package | does not exist |

A tenant has at most one compiler. The server keeps no record of the wanted
state. At each tick it calculates the state from the queue, so any replica
can lead a tick.

When you remove a tenant, its compiler goes too.
`DELETE /v1/tenants/{name}` deletes the Deployment, its NetworkPolicy and its
cache claim. It writes an empty value over the database URL and the Python
index URL in the Secret.

On Kubernetes, the compiler of a tenant is a Deployment `cloacina-compiler`
in the namespace of the tenant (`cloacina-tenant-<tenant>`), next to its
agents.

With the Docker actuator, it is one container with the labels
`cloacina.compiler=true`, `cloacina.compiler-tenant=<tenant>` and
`cloacina.compiler-credential=build-role`. The resources, the hardening, the
cache volumes, the cache claim and the NetworkPolicy below do not apply. The
container runs on the filesystem of the image, and its cargo home holds the
toolchain. A volume over it would keep an old toolchain after an image
upgrade, so the Docker actuator keeps no cache between starts.

**The claim keeps the caches.** A hardened tenant compiler mounts a
PersistentVolumeClaim `cloacina-compiler-cache` in the namespace of the
tenant. The claim holds the cargo home, the target folder and the `uv` cache.

- The server makes the claim at the first start. It uses the default storage
  class of the cluster, unless `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS`
  names one.
- The server keeps the claim when it sets the compiler to 0, and deletes it
  when you remove the tenant.
- So only the first start of the compiler of a tenant, or a start on a new
  claim, is a cold start. Its first build downloads and compiles each
  dependency.
- The server does not change a claim that exists. A new size or class applies
  to the next claim, after you delete the old one.
- Nothing prunes the claim. The target folder grows with the builds. A full
  claim fails a build with no space left.
- With `CLOACINA_TENANT_COMPILER_CACHE_CLAIM=false`, or with
  `hardened=false`, there is no claim. The caches are then `emptyDir` volumes,
  and each start from 0 replicas is a cold start.

A longer cooldown keeps a compiler running for longer. It also keeps the
requested CPU and memory of the pod reserved.

**Settings** (in the environment of the server; the chart renders them from
`fleet.compiler.*`):

| Variable | Chart value | Default | What it sets |
|---|---|---|---|
| `CLOACINA_TENANT_COMPILERS` | `enabled` | off (chart: on) | Run a compiler for each tenant. |
| `CLOACINA_TENANT_COMPILER_IMAGE` | `image` | `cloacina-compiler:latest` (chart: the image of `compiler.image`) | The compiler image. |
| `CLOACINA_TENANT_COMPILER_CARGO_FLAGS` | `cargoFlags` | empty (chart: `build --lib`) | The full cargo flag list, separated by spaces (`--cargo-flags-replace`). Empty keeps `build --release --lib --frozen --offline`. |
| `CLOACINA_TENANT_COMPILER_VENDOR_DIR` | `vendorDir` | unset | `--vendor-dir`: a path in the image. |
| `CLOACINA_TENANT_COMPILER_DEV_WORKSPACE` | `devWorkspace` | unset | `--dev-workspace`: a path in the image. Development only. |
| `CLOACINA_TENANT_COMPILER_TARGET_DIR` | `targetDir` | `/workspace/target` | `--cargo-target-dir`, when there is no cache claim. With the claim it is `/var/cloacina/cache/target`. |
| `CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S` | `buildTimeoutSeconds` | unset (the compiler's 600) | `--build-timeout-s`. |
| `CLOACINA_TENANT_COMPILER_POLL_INTERVAL_MS` | `pollIntervalMs` | `1000` | `--poll-interval-ms`. |
| `CLOACINA_TENANT_COMPILER_COOLDOWN_S` | `cooldownSeconds` | `300` | How long the queue must be empty before the server sets the compiler to 0. |
| `CLOACINA_TENANT_COMPILER_CPU_REQUEST`, `_MEMORY_REQUEST`, `_CPU_LIMIT`, `_MEMORY_LIMIT` | `resources` | `500m`, `1Gi`, `2`, `4Gi` | Requests and limits of the compiler container. |
| `CLOACINA_TENANT_COMPILER_CACHE_SIZE` | `cacheSize` | `8Gi` | Size limit of each cache `emptyDir` (cargo home, target folder), when there is no cache claim. |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM` | `cacheClaim.enabled` | `true` | A PersistentVolumeClaim for each tenant compiler, for the cargo home, the target folder and the `uv` cache. Hardened pods only. |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_SIZE` | `cacheClaim.size` | `20Gi` | The requested size of the claim: the sum of the `emptyDir` limits that it replaces (8Gi, 8Gi, 4Gi). |
| `CLOACINA_TENANT_COMPILER_CACHE_CLAIM_STORAGE_CLASS` | `cacheClaim.storageClass` | unset (the default class of the cluster) | The storage class of the claim. |
| `CLOACINA_TENANT_COMPILER_HARDENED` | `hardened` | `true` | The pod hardening below. |
| `CLOACINA_TENANT_COMPILER_DATABASE_URL` | `databaseUrlSecretRef` | the URL of the server | Where the tenant compilers reach the database: host, port, database and parameters. The compilers do not use its user and password: each compiler connects as the build role of its tenant. |
| `CLOACINA_TENANT_COMPILER_EGRESS` | `egress` | `internet` | Where a build can get crates from: `internet`, `all` or `none`. |
| `CLOACINA_TENANT_COMPILER_EGRESS_CIDRS` | `egressCidrs` | empty | More egress CIDR blocks, all ports. |
| `CLOACINA_TENANT_COMPILER_DATABASE_CIDRS` | `databaseCidrs` | empty | CIDR blocks of the database. |
| `CLOACINA_TENANT_COMPILER_HOME_SIZE` | `homeSize` | `4Gi` | Size limit of the home volume of a hardened pod. |
| `CLOACINA_TENANT_COMPILER_PYTHON_PLATFORMS` | `python.platforms` | unset (the compiler's `aarch64-linux`, `x86_64-linux`) | `CLOACINA_COMPILER_PYTHON_PLATFORMS` of the compiler, separated by commas. |
| `CLOACINA_TENANT_COMPILER_PYTHON_VERSION` | `python.version` | unset (the compiler's 3.11) | `CLOACINA_COMPILER_PYTHON_VERSION`. |
| `CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL` | `python.indexUrl`, or `python.indexUrlSecretRef` | unset (PyPI) | The package index. The server writes it into the Secret `cloacina-compiler-db`, not into the pod spec. |
| `CLOACINA_TENANT_COMPILER_PYTHON_WHEEL_DIR` | `python.wheelDir` | unset | `CLOACINA_COMPILER_PYTHON_WHEEL_DIR`: a folder of wheels in the image. |
| `CLOACINA_TENANT_COMPILER_PYTHON_OFFLINE` | `python.offline` | `false` | `CLOACINA_COMPILER_PYTHON_OFFLINE`. In a hardened pod it needs a wheel folder. |
| `CLOACINA_TENANT_COMPILER_PYTHON_UV_CACHE_DIR` | `python.uvCacheDir` | unset (hardened: `/var/cloacina/cache/uv` on the claim, or `/var/cloacina/uv-cache` with no claim) | `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR`. |
| `CLOACINA_TENANT_COMPILER_PYTHON_CACHE_SIZE` | `python.cacheSize` | `4Gi` | Size limit of the `uv` cache `emptyDir` of a hardened pod with no claim. |

The server stops at start, with a message that names the variable, if it
cannot use a value:

- a CIDR block that does not parse;
- an egress mode that it does not know;
- a Python platform that the compiler does not know;
- a Python version that is not `major.minor`;
- a folder that is not an absolute path;
- offline in a hardened pod with no wheel folder;
- a claim size that is not a storage quantity above zero;
- a storage class name that is not a DNS subdomain.

When the unpack limit (`CLOACINA_MAX_UNPACKED_BYTES`) of the server is not the
default, the server also gives it to each tenant compiler, as it does for the
agents that it starts.

**The pod.** With `hardened`:

- The pod runs as uid and gid `10001`, not root. It has the `RuntimeDefault`
  seccomp profile, a read-only root filesystem, no capabilities and no
  privilege escalation. It mounts no ServiceAccount token.
- The paths that a build writes are volumes. The home of the compiler
  (`/var/cloacina/home`: unpacked sources, logs and the Python vendor folders;
  `homeSize`, default 4 GiB) and `/tmp` (1 GiB) are `emptyDir` volumes.
- With the cache claim, the pod mounts the claim at `/var/cloacina/cache`. The
  cargo home (`cargo`), the target folder (`target`) and the `uv` cache (`uv`)
  are folders in it that the user of the compiler makes. The pod sets
  `fsGroup` `10001`. So that user can write to the claim on a storage class
  whose driver applies `fsGroup`. Most block storage does; some NFS drivers
  do not.
- With no claim, the caches are `emptyDir` volumes: the cargo home
  (`/var/cloacina/cargo`) and the target folder (each `cacheSize`, default
  8 GiB), and the `uv` cache (`/var/cloacina/uv-cache`, `python.cacheSize`,
  default 4 GiB).
- Uid `10001` must be able to use the image: the toolchain must be readable,
  and the image must need no writes outside those paths.
- The compiler listens on `127.0.0.1:9000` only, and the pod has no probe.

`hardened=false` runs the image as it is built, on its own filesystem. Use it
only for a development image that carries its caches.

**The database URL.** The server writes the URL into a Secret
`cloacina-compiler-db` in the namespace of the tenant. The pod reads it as the
environment variable `DATABASE_URL`. It is not on the command line of the pod.

- Its user is the build role of the tenant (below), with a password that the
  server set for this start.
- The host, port, database and parameters come from
  `CLOACINA_TENANT_COMPILER_DATABASE_URL` (chart:
  `fleet.compiler.databaseUrlSecretRef`), or from the URL of the server.
- The host must resolve from the tenant namespaces. Use a full Service name
  (`<service>.<namespace>.svc.cluster.local`), not a short one. A changed host
  gets to a compiler at its next start.
- When a Python package index URL is set, it is a second key of the same
  Secret, `python-index-url`. The pod reads it as
  `CLOACINA_COMPILER_PYTHON_INDEX_URL`.
- The server writes the Secret only when the compiler starts. So a changed
  index URL also gets to a compiler at its next start.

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
schema check of the compiler at start. The role has no right on another
schema, on any table of `public`, or to create a table. PostgreSQL refuses a
table that the tenant schema does not have; it does not read it from
`public`. `public$build` has these tables of `public` and nothing else there.

- **When the server makes it.** At tenant create; for each tenant at each
  server start, after the migrations of the tenant; and `public$build` at each
  server start. Each time it holds the migration lock. So a tenant made before
  this version gets its build role at the next start, with no step.
- **Grants after a migration.** The server gives the grants again after each
  migration of the tenant schema, whatever role ran it. A table that a later
  release adds for builds gets to the role at the start that makes it.
- **The password.** The server makes the role with no password, so no one can
  log in. The server sets a random password each time it starts the compiler
  of the tenant (from no Deployment, 0 replicas, or no container). It writes
  the URL only into the Secret of the compiler (Kubernetes) or the
  environment of the container (Docker), and keeps no copy. While the
  compiler runs, the server does not write the Secret again. So a pod that
  restarts reads a password that still works.
- **Rotation.** At each start of the compiler, so after each scale to zero
  (300 s of empty queue by default). A compiler that always has work keeps its
  password until it stops. To rotate now, scale the `cloacina-compiler`
  Deployment of the tenant to 0. The next tick with work starts it with a new
  password.
- **After an upgrade.** A tenant compiler that an older server made holds the
  URL of the server.
  - On Kubernetes, its pod template has no annotation
    `cloacina.io/build-credential`. At the first tick with work, the server
    sets a build role password and writes the Secret. It applies the
    Deployment with the annotation, which replaces the pod. This stops a build
    in progress; the sweeper puts it back in the queue.
  - On Docker, the server stops a compiler container without the label
    `cloacina.compiler-credential=build-role`. If there is work, a new one
    starts.
- **The own role of the tenant.** Tenant create also makes the tenant role.
  The server gives its password back one time. The server stores it nowhere
  and does not use it. A person who holds it can use it by hand.
- **What the database user of the server needs.** `CREATEROLE`, as for tenant
  create, and the ownership of the tenant tables (it runs the migrations). On
  PostgreSQL 16, a role with `CREATEROLE` can set the password only of the
  roles that it made.

**The network.** With `CLOACINA_FLEET_NETWORK_POLICY` on (the default), the
server writes a NetworkPolicy `cloacina-compiler` for the compiler pods:

- No ingress.
- Egress to cluster DNS.
- Egress to the database: TCP on the port of the database URL, to the blocks
  in `CLOACINA_TENANT_COMPILER_DATABASE_CIDRS`. When that list is empty, the
  egress goes to all destinations, because a NetworkPolicy cannot name a host.
- Egress for crates, by `CLOACINA_TENANT_COMPILER_EGRESS`:
  - `internet` (the default): TCP 443 to each public IPv4 address. The rule
    leaves out the private ranges (`10.0.0.0/8`, `172.16.0.0/12`,
    `192.168.0.0/16`, `100.64.0.0/10`) and the link-local range
    (`169.254.0.0/16`). So this rule opens no path to the cluster, the nodes
    or a cloud metadata address.
  - `all`: all destinations and ports.
  - `none`: nothing more.
- Egress to each block in `CLOACINA_TENANT_COMPILER_EGRESS_CIDRS`, on all
  ports: a registry mirror, a git host, a proxy.

The pods also get what the agent policy of the tenant allows: DNS and the
server.

**An install with no route to a registry:**

1. Set `egress` to `none`.
2. Leave `cargoFlags` empty, so that builds run `--frozen --offline`.
3. Set `vendorDir` to a cargo home in the compiler image that holds each crate
   that a build can use (see [The `cargo vendor` procedure](#the-cargo-vendor-procedure)).

If you have a mirror in the network, put its CIDR in `egressCidrs` instead.

## The describe step

After a build, the compiler reads the metadata of the package. It stores it
as one JSON document in `workflow_packages.metadata_document`. The document
holds:

- each task: ID, dependencies, trigger rules, retry policy, time limit,
  placement (pool, CPU, memory, inline), docs;
- the workflow name, its graph and the triggers that it subscribes to;
- each trigger: poll interval, or cron expression with timezone, catch-up
  policy and the limit on active executions;
- reactors with their accumulators;
- the graph of a reactor, with its accumulators, input strategy and topology;
- graphs with no trigger, and constructor nodes (for a Python package, each
  `cloaca.constructor(...)` as written);
- each bundled provider with its runtime (`native` or `wasm`), read from its
  `provider.json`;
- the parts of the package that would run tenant code in the process that
  loads it: a stream accumulator on a native provider, a Python stream
  accumulator, a poll accumulator in a Rust package. A server without single
  trust refuses such a package at load. A poll trigger and a Python poll
  accumulator are not in the list: their polls run on the agents of the
  tenant;
- declared params, declared secrets and declared surfaces;
- for a Python package: the entry module, `requires_python` and the Python
  version that imported it;
- `format_version`, the version of the document format (2).

To read the metadata, the compiler must run the code of the package. To open
a Rust library runs its load-time code. To import a Python package runs the
module. The compiler process does neither. It starts a child:

```
cloacina-compiler describe --library <file> --out <file>
cloacina-compiler describe --python-archive <file> [--vendored-set <file>]
  [--providers-dir <dir>] --out <file>
```

- **The child is the compiler binary**, started again in describe mode. It has
  the same fidius version and the same build profile as the compiler.
- **It is a build child, like `cargo`.** It gets the cleared environment (no
  `DATABASE_URL`), its own process group and the `--build-rlimit-*` limits.
  Its time limit is `--describe-timeout-s`, 120 seconds by default.
- **The child imports a Python package** with the dependencies of the platform
  of the compiler: the `vendor/` folder of the package, or the set that the
  compiler vendored for that platform. A compiler that vendors must have its
  own platform in `--python-platform`. Otherwise a package with locked
  dependencies has no set for the platform of the compiler, and the build
  fails. The Python that imports the package is the Python that the compiler
  binary links. It must be the Python of `--python-version`.
- **The compiler binary links the Python interpreter.** The host or the image
  needs the Python shared library (`libpython3.11` on Debian 12). The release
  image (`deploy/docker/compiler.Dockerfile`) and `docker/Dockerfile.compiler`
  install it.

A describe that fails, or that passes its time limit, fails the build. The
package gets `build_status` `failed`, and the reason goes in `build_error`. The
compiler does not try again a describe that passed its time limit.

### Packages built before the document existed

A package that an earlier version built has no document. The compiler
describes it from its stored build: the stored library, or the stored archive
for a Python package. No build runs, nothing is uploaded again, and the
package stays in service. The compiler looks for such packages at each sweep
tick (`--sweep-interval-s`), and describes up to five at each tick.

- A package that it can describe gets its document.
- A package that it cannot describe keeps `build_status` `success`, and gets
  the reason in `describe_error`. `GET /v1/tenants/{tenant}/workflows/{name}`
  and the versions list return `describe_error`, and `cloacinactl package
  inspect` prints it. The compiler does not try that package again until the
  package gets a new build, or the document format changes. An upload of the
  same archive starts no build. To get a document, publish a changed archive.

The compiler also describes again a package whose document has an older
format. A compiler of format 2 adds to a format 1 document the runtimes of the
bundled providers and the list of what would run in the process. The compiler
does not describe again a package that the server has refused
(`build_status` `failed`).

A per-target compiler (`--build-target`) does not describe.

With the tenant compilers of the server, a tenant that has a package with no
document gets its compiler started, as for a pending build. The `/v1/status`
of the compiler reports the count as `undescribed`.

## Python packages: vendoring dependencies

A Python package has nothing to compile. Its build step is its dependencies.
The compiler looks at the unpacked package:

| The package has | The compiler |
|---|---|
| a `vendor/` folder | uses the package as it is. It runs no `uv` and downloads nothing. |
| no `vendor/`, and no dependencies in `pyproject.toml` | does nothing. |
| no `vendor/`, dependencies in `pyproject.toml`, and a `requirements.lock` | vendors: it installs the wheels that the lock names, for each platform of its settings, and stores one set for each platform. |
| no `vendor/`, dependencies, and no `requirements.lock` | fails the build. It does not resolve versions: what runs is what the publisher locked with `cloacinactl package build`. |

A server or an agent that loads the package gets the set of its own platform
(`GET /v1/agent/python-vendor/{digest}` for an agent), and unpacks it into
`vendor/<platform>/`. The compiler does not change the uploaded archive.

### How it vendors

For each platform, the compiler runs:

```
uv pip install --requirement requirements.lock --target <folder>
  --python-platform <platform> --python-version <version>
  --only-binary :all: --require-hashes --no-deps --link-mode copy
  --no-config --no-python-downloads
```

- **Wheels only.** `--only-binary :all:` refuses a dependency that has no
  wheel for the platform. The build fails and names it. `uv` builds no source
  distribution, so no code of a dependency runs in the compiler: `uv` only
  unpacks wheels.
- **Exactly what the lock names.** `--no-deps` installs the pins of the lock
  file and nothing else. `--require-hashes` refuses a wheel whose hash is not
  in the lock file.
- **The compiler checks the lock file first.** The file can hold pinned
  versions (`name==version`) with `--hash` lines, environment markers and
  comments. An option line (`-r`, `--index-url`, `--find-links`, …), a URL
  or a path fails the build before `uv` starts. Such a line would make `uv`
  read a file or a server that the author of the package chose.
- **`--no-config`.** `uv` runs in the folder of the package. A `uv.toml` or a
  `[tool.uv]` table in the package does not change the index.
- **It is a build child, like `cargo`.** `uv` gets the cleared environment,
  the `--build-timeout-s` limit and the `--build-rlimit-*` limits of each
  build child. It also gets the proxy and certificate variables
  (`HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY`, `ALL_PROXY`, `SSL_CERT_FILE`,
  `SSL_CERT_DIR`). The limits apply to each `uv` run, one for each platform.
- `uv` needs a Python interpreter on the machine. It does not download one.

Before it stores the set of each platform, the compiler checks it against the
archive limits (`--max-unpacked-bytes`, 10,000 entries, 10 times the archive
size). If a loader would refuse the set, the build fails, with the size in
the error.

### Settings

| Flag | Env | Default | Meaning |
|---|---|---|---|
| `--python-platform <ARCH-OS>` (repeatable, or a list separated by commas) | `CLOACINA_COMPILER_PYTHON_PLATFORMS` | `aarch64-linux`, `x86_64-linux` | The platforms to vendor for: the platforms of the servers and agents that load Python packages. One of `aarch64-linux`, `x86_64-linux`, `aarch64-macos`, `x86_64-macos`, `x86_64-windows`. A package that the compiler vendored loads only on these platforms. |
| `--python-version <MAJOR.MINOR>` | `CLOACINA_COMPILER_PYTHON_VERSION` | `3.11` | The Python of the wheels: the Python of the servers and agents (3.11 in the official images). A package whose `requires_python` excludes it fails to build. |
| `--python-index-url <URL>` | `CLOACINA_COMPILER_PYTHON_INDEX_URL` | PyPI | The package index. The compiler gives it to `uv` in the environment (`UV_DEFAULT_INDEX`), not on the command line. For a URL with a password, set the variable, not the flag. |
| `--python-wheel-dir <DIR>` | `CLOACINA_COMPILER_PYTHON_WHEEL_DIR` | unset | A folder of wheel files (`uv --find-links`): one more source of wheels, next to the index. `uv` still reads the index. With `--python-offline` the folder is the only source. |
| `--python-uv-cache-dir <DIR>` | `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR` | the cache of `uv`, under the home folder | The cache folder of `uv`. The user of the compiler must be able to write to it. |
| `--python-offline` | `CLOACINA_COMPILER_PYTHON_OFFLINE` | off | No network for Python builds (`uv --offline`). With a wheel folder, `uv` reads only the folder (`--no-index`). With no wheel folder, the `uv` cache must hold each wheel. The compiler does not start with `--python-offline` and neither a wheel folder nor a cache folder. |
| `--uv <PATH>` | `CLOACINA_UV` | `uv` on `PATH` | The `uv` program. |

A per-target compiler (`--build-target`) does not vendor. The primary
compiler vendors for each platform of its settings in one build.

The Helm chart sets these values for its own compiler from `compiler.python.*`
(`platforms`, `version`, `indexUrl`, `wheelDir`, `offline`, `uvCacheDir`). The
default `uvCacheDir` of the chart is `/tmp/uv-cache`, on the `/tmp` volume of
the pod, because the root filesystem of the pod is read-only.

### What the compiler downloads, and from where

With the default settings, a Python build opens HTTPS connections to the
package index and to the host that serves its files. For PyPI, these are
`pypi.org` and `files.pythonhosted.org`. The build downloads the wheels that
the lock file names, and the index pages of those distributions. It sends
credentials only when the operator set them: in the index URL, or in the
`.netrc` file of the user of the compiler.

If you limit the egress of the compiler (a firewall, or a NetworkPolicy), do
one of these:

- allow TCP 443 to the index and its file host;
- point `--python-index-url` at a mirror in your network;
- run with `--python-offline`, and put the wheels in the image (next section).

### A compiler image that carries the wheels

A compiler can vendor with no network when its image holds the wheels. Teams
then pin the versions that the image holds.

1. Write the stack as a `pyproject.toml` and lock it, as a team does for a
   package:

   ```toml
   [project]
   name = "wheel-stack"
   version = "1.0.0"
   dependencies = ["pyarrow==26.0.1", "duckdb==2.0.1", "pyiceberg==0.12.0"]
   ```

   ```bash
   uv pip compile pyproject.toml --universal --python-version 3.11 \
     --generate-hashes --output-file stack.lock
   ```

2. Build an image on top of the compiler image. A first stage downloads the
   wheels of the lock for the two Linux architectures. The second stage copies
   them in:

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

   The compiler image must hold `uv` and a Python interpreter.
   `docker/Dockerfile.compiler` has both.

3. Start the compiler with the folder and no network for Python builds:

   ```bash
   cloacina-compiler \
     --python-wheel-dir /opt/cloacina/wheels \
     --python-offline \
     --python-uv-cache-dir /tmp/uv-cache
   ```

   With the chart: `compiler.python.wheelDir=/opt/cloacina/wheels` and
   `compiler.python.offline=true`.

4. Give `stack.lock` to the teams. A package whose lock file pins a version
   that is not in the folder fails to build. The error names the distribution
   and the folder:

   ```
   `pyarrow` was not found for x86_64-linux with Python 3.11 in the wheel source
   of this build (the wheel folder /opt/cloacina/wheels, no network).
   ```

You can put a `uv` cache in the image in place of a wheel folder. Fill the
cache in the image build with the same install that the compiler runs:

```dockerfile
RUN for platform in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do \
      uv pip install --requirement /stack.lock --target /tmp/fill-$platform \
        --python-platform $platform --python-version 3.11 \
        --only-binary :all: --require-hashes --no-deps \
        --cache-dir /opt/cloacina/uv-cache || exit 1; \
    done && rm -rf /tmp/fill-*
```

Then start the compiler with
`--python-uv-cache-dir <that folder> --python-offline`. The user of the
compiler must be able to write to the cache folder.

A wheel folder without `--python-offline` adds to the index. `uv` still reads
the index for each distribution. It finds in the folder the wheels that the
index does not have (a private wheel, for example).

### Python in the compilers the server makes

A [tenant compiler](#compilers-the-server-makes) vendors in the same way as
the chart's own compiler. The server gives it the settings of
`CLOACINA_TENANT_COMPILER_PYTHON_*` (chart: `fleet.compiler.python.*`) as the
`CLOACINA_COMPILER_PYTHON_*` variables of the compiler. If one is not set,
the compiler uses its default. All tenant compilers get the same settings.

**The image.** `fleet.compiler.image` (by default the image of
`compiler.image`) must hold `uv` and a Python interpreter.

- The release image `ghcr.io/colliery-io/cloacina-compiler` comes from
  `deploy/docker/compiler.Dockerfile`. It copies `uv` to `/usr/local/bin/uv`
  and installs `python3` (3.11 on Debian bookworm).
- The dev and e2e image of `docker/Dockerfile.compiler` does the same.
- A test of `cloacina-server` checks that both Dockerfiles copy `uv` and
  install `python3`, with one `uv` version.

For an image of your own, check it before you use it:

```bash
docker run --rm --entrypoint uv <image> --version
docker run --rm --entrypoint python3 <image> --version
```

In an image with no `uv`, a build that vendors fails. The error says that the
compiler image must hold `uv`.

**The egress.** A Python build downloads from the package index, through the
NetworkPolicy of the compiler:

| `fleet.compiler.egress` | What a Python build needs |
|---|---|
| `internet` (the default) | Nothing more for PyPI: the rule allows TCP 443 to public IPv4 addresses, where `pypi.org` and `files.pythonhosted.org` are. |
| `all` | Nothing more. |
| `none` | `python.offline=true` and `python.wheelDir`: an image that carries the wheels (see [A compiler image that carries the wheels](#a-compiler-image-that-carries-the-wheels)). |

An index in the cluster or in the private network has a private address, and
the `internet` rule leaves it out. Put its CIDR in
`CLOACINA_TENANT_COMPILER_EGRESS_CIDRS` (chart: `fleet.compiler.egressCidrs`),
and its URL in `python.indexUrl` or `python.indexUrlSecretRef`. The rule is
for IPv4 only.

**The index URL** can hold a password. The server writes it into the Secret
`cloacina-compiler-db` of the tenant namespace, next to the database URL. The
pod reads it from there. It is in no pod spec and in no log.

**The space.** In a hardened pod, the `uv` cache is a folder of the cache
claim (`cacheClaim.size`, default 20 GiB, shared with the cargo caches). With
no claim, it is its own `emptyDir` at `/var/cloacina/uv-cache`
(`python.cacheSize`, default 4 GiB). The build folder is in the home
(`homeSize`, default 4 GiB).

- For each platform in turn, a build holds the filled folder, its archive and
  an unpacked check of the archive. Then only the archive stays.
- For example, a heavy set of 286 MiB unpacked (an 81 MiB archive) for the two
  default platforms needs about 0.75 GiB of the home at its peak. The source
  of the package and the logs also use the home. The `uv` cache holds the
  wheels on its own volume.
- Kubernetes evicts a pod that writes past a size limit. Its build stays
  `building` until the sweeper of a compiler puts it back in the queue. The
  next time, it runs out of space in the same way. For larger sets, raise
  `homeSize` and `python.cacheSize`, or vendor for fewer platforms.
- A `uv` cache in the image does not work in a hardened pod, because the root
  filesystem is read-only. A wheel folder in the image works, because `uv`
  only reads it.

**A cold start downloads each wheel.** With the cache claim, the `uv` cache
stays when the server sets the compiler of a tenant to 0. So only the first
start of the compiler of the tenant, or a start on a new claim, is cold. The
first Python build then downloads from the index each wheel that its lock
file names, for each platform. The cost is the size of those wheels over the
link from the cluster to the index. Later builds, after a restart too, read
the cache for the wheels that it holds. With no claim
(`cacheClaim.enabled=false`, or `hardened=false`), the `uv` cache does not
stay between starts, and each start from 0 replicas is cold. A wheel folder in
the image, with `python.offline=true`, downloads nothing at any start.

## Flag reference

Some compiler flags have an environment variable; the table names each one.

| Flag | Env | Default |
|---|---|---|
| `--bind` | none | `127.0.0.1:9000` (`/health`, `/v1/status`, `/metrics`) |
| `--metrics-bind` | `CLOACINA_COMPILER_METRICS_BIND` | unset (`/metrics` on `--bind`) |
| `--database-url` | `DATABASE_URL` | required |
| `--home` | `CLOACINA_HOME` | `$HOME/.cloacina` |
| `--tenant-schema` | `CLOACINA_TENANT_SCHEMA` | unset (the `public` schema) |
| `--build-target` | `CLOACINA_BUILD_TARGET` | unset (a native host build) |
| `--build-target-package` | `CLOACINA_BUILD_TARGET_PACKAGE` | unset (all packages) |
| `--poll-interval-ms` | none | 2000 |
| `--heartbeat-interval-s` | none | 10 |
| `--stale-threshold-s` | none | 60 |
| `--sweep-interval-s` | none | 30 |
| `--build-timeout-s` | `CLOACINA_COMPILER_BUILD_TIMEOUT_S` | 600 |
| `--describe-timeout-s` | `CLOACINA_COMPILER_DESCRIBE_TIMEOUT_S` | 120 |
| `--vendor-dir` | `CLOACINA_COMPILER_VENDOR_DIR` | unset (cargo uses `~/.cargo`) |
| `--dev-workspace` | `CLOACINA_COMPILER_DEV_WORKSPACE` | unset (development only) |
| `--cargo-flag` (repeatable) | none | added to `build --release --lib --frozen --offline` |
| `--cargo-flags-replace` (repeatable) | none | unset (replaces the full default flag list) |
| `--cargo-target-dir` | none | unset (the `target/` of each build) |
| `--build-rlimit-cpu` | `CLOACINA_COMPILER_BUILD_RLIMIT_CPU` | the value of `--build-timeout-s` |
| `--build-rlimit-mem` | `CLOACINA_COMPILER_BUILD_RLIMIT_MEM` | `4G` |
| `--build-rlimit-files` | `CLOACINA_COMPILER_BUILD_RLIMIT_FILES` | 1024 |
| `--build-rlimit-procs` | `CLOACINA_COMPILER_BUILD_RLIMIT_PROCS` | 256 |
| `--max-unpacked-bytes` | `CLOACINA_MAX_UNPACKED_BYTES` | 524288000 (500 MiB) |
| `--log-retention-days` | none | 14 (`0` keeps all log files) |
| `--python-platform` (repeatable) | `CLOACINA_COMPILER_PYTHON_PLATFORMS` | `aarch64-linux`, `x86_64-linux` |
| `--python-version` | `CLOACINA_COMPILER_PYTHON_VERSION` | `3.11` |
| `--python-index-url` | `CLOACINA_COMPILER_PYTHON_INDEX_URL` | unset (PyPI) |
| `--python-wheel-dir` | `CLOACINA_COMPILER_PYTHON_WHEEL_DIR` | unset |
| `--python-uv-cache-dir` | `CLOACINA_COMPILER_PYTHON_UV_CACHE_DIR` | unset (the cache of `uv`) |
| `--python-offline` | `CLOACINA_COMPILER_PYTHON_OFFLINE` | off |
| `--uv` | `CLOACINA_UV` | `uv` |
| `--verbose`, `-v` | none | off (debug log lines) |

**Tenant and target flags:**

- `--tenant-schema` limits the compiler to the PostgreSQL schema of one
  tenant, for build isolation. The compiler claims and builds **only** the
  pending packages of that tenant. It uses separate source, logs and target
  folders, so nothing leaks between tenants. Run one compiler for each tenant,
  or let the server run them (see
  [How many compilers a deployment runs](#how-many-compilers-a-deployment-runs)).
  Leave it out for the default `public` schema.
- `--build-target` runs the compiler as a per-target compiler for one triple
  (for example `x86_64-linux`). It fills `package_artifacts` for the
  successful packages that have no library for that architecture. Run the
  container on that architecture. `--build-target-package` limits the scan to
  one package name. It has an effect only with `--build-target`.

> **`--cargo-flag` adds to the default list** (`build --release --lib
> --frozen --offline`). A new flag thus never removes the offline posture. To
> replace the full list, use `--cargo-flags-replace`, for example for an
> online build without `--frozen --offline`. The list that you give must start
> with the cargo subcommand (usually `build`). You cannot use the two flags
> together.

## Audit events: what to grep

The compiler writes two structured events for each build through `tracing`:

- **`compiler.build.started`**: after the source archive is unpacked and the
  content hashes are calculated, just before the cargo process starts.
- **`compiler.build.finished`**: one time for each build, for each result
  (success, failure, kill at the time limit).

Send the `tracing` output to the sink that you choose (a file, journald, Loki,
a SIEM). The fields of the events:

### `compiler.build.started` fields

- `build_claim_id`: the UUID of the build row.
- `package_name`, `package_version`: the package that was published.
- `cargo_toml_hash`: the SHA-256 hex of the unpacked `Cargo.toml`, or
  `<absent>` for a package with no `Cargo.toml`.
- `cargo_lock_hash`: the SHA-256 hex of the unpacked `Cargo.lock`, or
  `<none>`.
- `compiler_instance_id`: the UUID of the compiler process. The compiler makes
  it at start and writes it on the `cloacina-compiler starting` log line. Use
  it to find the compiler instance of each build.

### `compiler.build.finished` fields

All fields of the started event, and also:

- `outcome`: `success`, `failed` or `timeout_killed`.
- `exit_status`: the exit code of cargo if it exited normally, else `<none>`.
- `exit_signal`: the signal name (`SIGKILL`, `SIGSEGV`, `SIGABRT`, …) if a
  signal stopped cargo, else `<none>`.
- `wall_clock_ms`: the total time from the start of the build to the event.
- `failure_reason`: a message for the operator on failure (for example
  `dependencies not available offline: foo, bar`), else `<none>`.
- `sandbox_level`: the isolation that the build ran under. The compiler writes
  `none`.

### Grep recipes

The compiler writes its log file as text lines with `key=value` fields, in
`<home>/logs/compiler.<date>.log` (one file each day). A text value of a
`tracing` field has quotes (`event_type="compiler.build.finished"`). A UUID
or an outcome has none (`outcome=failed`).

To find all lines of one build by its claim ID:

```bash
grep 'build_claim_id=<uuid>' ~/.cloacina/logs/compiler.*.log
```

To find the kills by a signal (for example an rlimit):

```bash
grep 'event_type="compiler.build.finished"' ~/.cloacina/logs/compiler.*.log \
  | grep 'outcome=failed' \
  | grep -E 'exit_signal="(SIGKILL|SIGSEGV|SIGABRT)"'
```

A kill by an rlimit has `outcome=failed` and an `exit_signal`. There is no
separate outcome for it, because a rule on the signal alone is not reliable
across kernels.

To find each build of a package version:

```bash
grep 'event_type="compiler.build.finished"' ~/.cloacina/logs/compiler.*.log \
  | grep 'package_name=my-workflow' \
  | grep 'package_version=1.2.3'
```

## Observability

`cloacina-compiler` serves a Prometheus `/metrics` endpoint on the same port
as `/health` and `/v1/status` (default `127.0.0.1:9000`). With
`--metrics-bind <ADDR>` (env `CLOACINA_COMPILER_METRICS_BIND`), it serves
`/metrics` only on that address, and the `--bind` listener answers 404 for
`/metrics`. The [Metrics Catalog](../../../reference/metrics-catalog/#compiler-metrics)
lists the metrics, for example `cloacina_compiler_builds_total{status}`,
`cloacina_compiler_queue_depth{state}`, `cloacina_compiler_sweep_resets_total`
and `cloacina_compiler_build_duration_seconds`.

The compiler writes one log file each day to
`<home>/logs/compiler.<date>.log` (`~/.cloacina/logs/` by default), and also
writes to stderr. `--log-retention-days <N>` sets how many files it keeps
(default 14; `0` keeps all). `cloacinactl daemon start` and `cloacinactl
server start` have the same flag.

## Related

- [Compiler + Server Deployment Runbook](../compiler-deployment-runbook/): deploy the server and the compiler on bare metal, Compose and Kubernetes.
- [Production Deployment](../production-deployment/): TLS termination for the server of `cloacinactl server start`. This is separate from the compiler.
- [Use cloacina-compiler Locally](../use-cloacina-compiler-locally/): the local path on a laptop or in CI, with no service.
- [Metrics Catalog](../../../reference/metrics-catalog/): all `cloacina_*` and `cloacina_compiler_*` metrics.
- **ADR-0005**: the trust model of the deployment modes (why the compiler builds on Linux, for one tenant).
