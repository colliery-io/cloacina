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

A compiler that the server starts for one build does not claim: the server
claims the row and starts the compiler with `--build-id`. See
[Compilers the server makes](#compilers-the-server-makes).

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

   The two commands ask the compiler at `127.0.0.1:9000`. For a compiler on
   another address, add `--addr <ADDR>` with the `--bind` of that compiler.
   The status counts the packages of the tenant that the compiler builds.

### The Rust toolchain of the builds

A Rust package needs `rustc` 1.100 or later, the version that the Cloacina
crates need. The compiler runs the `cargo` and the `rustc` of its `PATH`.
With rustup, that is the default toolchain of the machine.

At start the compiler runs `rustc --version`:

- If the toolchain is new enough, the log has the line
  `the Rust toolchain of the builds` with the version.
- If the toolchain is older, the log has a warning with the version that the
  compiler found and the version that it needs. The compiler still starts,
  because a Python package needs no `rustc`. Each build of a Rust package
  then fails, and the build error starts with
  `the Rust toolchain of the compiler is too old`.
- If the compiler finds no `rustc`, the log has a warning with the cause.

To set the toolchain of one compiler, give it `RUSTUP_TOOLCHAIN`. The
default toolchain of the machine does not change:

```bash
RUSTUP_TOOLCHAIN=1.100.0 cloacinactl compiler start --bind 127.0.0.1:9000 --database-url "$DATABASE_URL"
```

The release image has its own toolchain.

With Docker Compose, `deploy/docker-compose/cloacina.yml` starts PostgreSQL,
the server and the compiler: see
[Run Cloacina with Docker Compose](../run-with-docker-compose/).
On Kubernetes, see [Deploying to Kubernetes](../deploying-to-kubernetes/).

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
- The `cargo` children also keep `CARGO_BUILD_JOBS` when it is a whole
  number above 0.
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
(`<tenant>$build$<database>`, or `public$build$<database>`), with
`--tenant-schema <tenant>`. For a compiler that you run yourself, set a password
with `ALTER ROLE "<tenant>$build$<database>" WITH PASSWORD '…'`.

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

Give each flag one time for each cargo flag. This command builds with network
access and keeps the `Cargo.lock` of each package:

```bash
cloacinactl compiler start --database-url "$DATABASE_URL" --tenant-schema acme \
  --cargo-flags-replace build --cargo-flags-replace --lib --cargo-flags-replace --locked
```

Without `--frozen` or `--offline`, `cargo fetch` first downloads the
dependencies. Then the compile runs with `--offline` added. The Helm chart
replaces the flags with `build --release --lib --locked`, so a chart
deployment builds this way.

#### The lock of a package

With `--locked` in the flags, the compiler keeps the `Cargo.lock` of the
package as it is:

- A package with a `Cargo.lock` builds with the versions of the lock. The
  fetch also runs with `--locked`, so it does not write the lock. A lock that
  does not agree with `Cargo.toml` fails the build with the message
  `Cargo.lock of the package does not agree with its Cargo.toml`. Run
  `cargo check` in the package folder to update the lock, then pack and
  upload the package again.
- A package with no `Cargo.lock` gets one from the fetch, with the newest
  versions that agree with `Cargo.toml`. Then the build runs with that lock.

To give a package the lock of your repository, see
[Use Crates of Your Repository in a Package](../use-crates-of-your-repository/).

Without `--locked`, the fetch updates a lock that does not agree with
`Cargo.toml`, and the build can use other versions than the lock names.
`--frozen` is `--locked` and `--offline` together: it needs a `Cargo.lock`
in each package.

#### Release or debug build

`--release` builds with the release profile of cargo. The code of the
package runs faster, and the build takes longer. Without `--release`, cargo
builds with the debug profile. Use a debug build for development, when build
time is more important than run time.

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
build timeout), `--build-rlimit-mem` (memory, default `8G`),
`--build-rlimit-files` (default `1024`) and `--build-rlimit-procs` (default
`32768`).

If the hard limit of the compiler process is lower than one of these, each
build process gets the hard limit. The log of the compiler has one warning for
each such limit. In a container, `docker run --ulimit` sets the hard limits.

If a known good package fails, and the audit log shows `exit_signal`
`SIGKILL` or `SIGSEGV`, raise `-mem` first. There is no "off" value: give a
large value, for example `u64::MAX`.

`--build-rlimit-procs` is not a limit of one build. The kernel counts every
process and thread of the user id on the host against it, also those of other
containers and pods. The server, the agents and the builds all run as uid
`10001` in the images, so a busy node holds many of these tasks. A build that
fails with `failed to spawn thread` or `Resource temporarily unavailable`
(`os error 11`) hit this limit: raise it. The default is a backstop for the
whole uid.

The limit of one build is the pids limit of its container:

- **Docker.** The server starts each build container with a pids limit of
  4096 (`docker run --pids-limit`).
- **Kubernetes.** A pod spec has no pids limit. The kubelet sets one for each
  pod with `podPidsLimit` in its configuration file (`--pod-max-pids` on the
  command line). It is a node setting, and the chart cannot set it. Set it on
  the nodes that run build Jobs, for example to `4096`. Without it, a build
  can start tasks until `--build-rlimit-procs` or the node's `pid_max` stops
  it.

`--build-rlimit-mem` limits the address space of each process of a build. It
does not limit the memory that the build uses. If a process gets no more
memory, the build error of the package names the limit and the flag. `rustc` maps the library file
of each dependency into its address space. When one `rustc` needs more than
the limit, the build fails with this error, and with no signal:

```text
error[E0786]: found invalid metadata files for crate `tokio_util`
  = note: failed to mmap file '.../libtokio_util-....rlib': Cannot allocate memory (os error 12)
```

Raise `--build-rlimit-mem` when a build fails in this way. The default is for
a package with a provider that has many large dependencies. The providers
`cloacina-provider-glue` and `cloacina-provider-iceberg` are examples: each
one compiles the crate `aws-sdk-glue`. In a release build on macOS (arm64),
the `rustc` of that crate had 3.8 GiB of resident memory at its peak. A
process needs more address space than resident memory, so `4G` is too small.

The describe step reads the metadata of a built package. For this step, the
same value limits the writable memory of the process, and not its address
space. The step imports the module of a Python package, and the import can
start WASM members of providers. The WASM engine reserves more than 4 GiB of
address space for each one and uses little of it. The kernel does not count
shared memory in this limit. The memory limit of the container does.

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

### 6. Allow a local folder

A package can use a provider or a crate that is on the disk of the compiler, by
its absolute path. By default the compiler refuses such a package before it
runs `cargo`. If the compiler reads a file at such a path, the build error can
show text of the file to the author of the package.

To allow a folder, start the compiler with `--allow-local-path`. Repeat the
flag, or give a comma-separated list:

```bash
cloacina-compiler --allow-local-path /workspace/providers --database-url "$DATABASE_URL"
```

| Compiler | Setting |
|----------|---------|
| `cloacina-compiler` and `cloacinactl compiler start` | `--allow-local-path` or `CLOACINA_COMPILER_ALLOW_LOCAL_PATH` |
| `cloacinactl compiler start`, in `config.toml` | `[compiler] allow_local_paths = ["/workspace/providers"]` |
| A build that the server starts | `CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH` on the server, for the image of the compiler |
| The chart, builds that the server starts | `fleet.compiler.allowLocalPaths` |
| The chart, its own compiler | `compiler.allowLocalPaths` |

- The check follows symbolic links. A link in an allowed folder does not lead
  out of it.
- The compiler refuses a path with `..`.
- A `file:` URL of a git dependency or of a registry index is an absolute path
  too.
- The check reads the paths in `.cargo/config.toml` of the package too.
- The compiler trusts the files in the folder. It does not check the paths in
  a `Cargo.toml` there.
- `--dev-workspace` allows its folder.
- In a build that the server starts, the fetch container and the build
  container get the same setting.

Allow only a folder whose files each author of a package can read. This setting
is not a sandbox: the code of a package that builds can read each file that the
compiler can read.

## The builder key

The compiler signs its builds with a [builder key](../security/manage-builder-keys/).
A build that the server starts gets the key of its tenant. A compiler that you
run yourself makes its own key in its home folder. It can also read the key from
`CLOACINA_BUILDER_KEY` or from the file of `--builder-key-file`.

## The check of the author

Before the compiler fetches a dependency or runs code of a package, it checks the
signature of the author. A package of a revoked or unknown author gets the build
status `failed`. With `--require-signatures`, the compiler also refuses a package
with no signature, and it does not start without a builder key. Give it the same
`--require-signatures` and `--verification-org-id` as the server. See
[Require signed packages](../require-signed-packages/#how-the-compiler-checks-a-package).

## The schema check at start

The compiler runs no migration. Only the server migrates. At start the
compiler reads its schema:

- If the schema of `--tenant-schema` does not exist, the compiler waits for
  it and builds nothing. It logs `waiting for the tenant schema`, with the
  name, at WARN every 30 seconds, and `/v1/status` answers
  `"status": "waiting_for_schema"`. The wait has no time limit: you can
  start the compiler before you create the tenant. When the tenant exists,
  the compiler goes on with no restart. If the name is wrong, stop the
  compiler and start it with the correct name. A compiler in a
  [one-shot mode](../../../reference/cli/#one-shot-modes-of-cloacina-compiler)
  does not wait: it exits with code `1`.
- If you remove the tenant while the compiler runs, the next claim fails
  with an error that names the schema. The compiler then waits in the same
  way, with the same log line and the same status, and builds nothing. It
  never builds the packages of `public`. Stop it, or create the tenant
  again: it then goes on with no restart.
- If the schema has some migrations of the compiler binary missing, the
  compiler logs `waiting for the server to migrate the schema` every 30
  seconds. After 10 minutes it exits with an error.
- If a release more than one minor ahead of the compiler last migrated the
  schema, the compiler exits at once. A compiler of 0.15 also exits at once on
  a schema of 0.16
  ([The full stop at 0.16.0](../production-deployment/#the-full-stop-at-0160)).

See [The database schema](../../../reference/compatibility-promise/#the-database-schema).

## How many compilers a deployment runs

A compiler serves one schema. Each tenant, `public` included, needs a
compiler for its builds. The server can start the builds for you, or you can
deploy a compiler for each schema with `--tenant-schema`. A compiler with no
`--tenant-schema` serves `public`. A package published to a tenant with no
compiler stays `pending`, for a Rust package and for a Python package. After
one minute, `cloacinactl package inspect <id>` shows a `Pending` line that
names the tenant.

### Compilers that share a target folder

Compilers that you run yourself can have the same `--cargo-target-dir`, if the
file system of the folder has file locks. The builds in that folder run one
after the other, and each package version gets its own library. The time that a
build waits counts in its `--build-timeout-s`.

Give the compilers of each tenant their own folder. The build code of a tenant
can write to the target folder. In a shared folder, it can change the output of
the builds of other tenants.

### Compilers the server makes

With a fleet actuator (`CLOACINA_FLEET_ACTUATOR=kubernetes` or `docker`) and
`CLOACINA_TENANT_COMPILERS=true`, the server starts the builds itself. With
`fleet.actuator=kubernetes`, the Helm chart sets both, and renders no
compiler of its own. `public` builds in `cloacina-tenant-public`, as each
tenant does. The settings are the `CLOACINA_TENANT_COMPILER_*` variables
(chart: `fleet.compiler.*`): see
[Environment Variables](../../../reference/environment-variables/). The server
stops at start, with a message that names the variable, if it cannot use a
value.

Each build is one run of `cloacina-compiler --build-id <package id>`. It
builds one package, writes the result to the row and ends. No compiler runs
between builds. At each tick of the fleet loop
(`CLOACINA_AUTOSCALE_INTERVAL_S`, default 30 s), the server:

1. Ends the builds that ended, and deletes their Jobs or containers.
2. Sets a `building` row with no build back to `pending`.
3. Starts a build for each `pending` row, the oldest row first, one tenant
   after the other, until a cap stops it:
   - a tenant has at most 4 live builds;
   - the cluster has at most `CLOACINA_TENANT_COMPILER_MAX_BUILDS` live
     builds (chart `fleet.compiler.maxBuilds`, default 16).
4. Starts one maintenance build (`--maintenance`) for a tenant with packages
   to describe or to check. It counts in the caps. A package that waits for
   the next try of a failed maintenance fetch is not to check until then.

The server claims the row (`building`) before it starts the build. When you
remove a tenant, the server deletes its builds, its NetworkPolicy and its
cache claim.

Which failed builds the server tries again:

| End of the build | Package | Retry |
|---|---|---|
| The compiler wrote `failed` (exit 3) | `failed` | No. It is the result of the build. |
| `OOMKilled` | `failed` | No. A new build of the same package uses the same memory. |
| `DeadlineExceeded` | `failed` | No. A new build of the same package takes the same time. |
| Another end with no result on the row, for example `Unknown (exit 255)` (the pod was lost to a node or k3s restart) or exit 1 (the compiler could not read or write the row) | `pending`, then `building` again | Yes, at most 2 times. |

A build that ends with no result 3 times ends `failed` with
`the build Job failed: <reason> (retried 2 times)`. The replica that leads
the fleet loop keeps the count in memory: a new leader or a restart of the
server starts the count again. A pod that a node drain or an eviction stopped
does not count: Kubernetes makes a new pod for the same Job.

On Kubernetes, a build is a Job `cloacina-build-<package id>` in
`cloacina-tenant-<tenant>`, next to the agents. A maintenance build is a Job
`cloacina-build-maintenance-<suffix>`. The pods have the label
`app.kubernetes.io/name=cloacina-compiler`. A Job has:

- `backoffLimit: 0`, and a `podFailurePolicy`: a non-zero exit fails the Job;
  a pod that a node drain or an eviction stopped does not count;
- `activeDeadlineSeconds`: the build timeout (default 600 s) and 420 s;
- `ttlSecondsAfterFinished: 3600`. The server deletes the Job before that,
  when it reads the end.

The status of a build Job follows the build status of the package:

| Job | Package | Meaning |
|---|---|---|
| Complete | `success` | The build wrote its result. |
| Failed, exit 3 | `failed` | The build or the fetch failed. `build_error` holds the reason. |
| Failed, `OOMKilled` or `DeadlineExceeded` | `failed`, `build_error` starts with `the build Job failed:` | The pod failed before the compiler wrote a result. The server writes the reason. |
| Failed, another end | `pending`, or `failed` after 2 retries | The pod failed before the compiler wrote a result, for example `Unknown (exit 255)`. The server builds the package again. |

A Job that ends with exit 0 and leaves the package `building` gets
`failed` with `the build Job ended with no result`. A maintenance build ends
Complete when its passes ran, also when a package failed its check: the
result of each package is on the package. With the Docker actuator, the exit
code of the build container has the same meaning.

With the Docker actuator, a build is one container with the labels
`cloacina.compiler=true`, `cloacina.compiler-tenant=<tenant>` and
`cloacina.build-id=<package id>` (or `maintenance`). The label
`cloacina.deployment` names the server that started it (see [Two servers on
one Docker
daemon](../deploy-an-execution-agent-fleet/#two-servers-on-one-docker-daemon)).
The container has no hardening and no NetworkPolicy, and no resource limits.

**The resources.** A build pod has a request of 1 CPU and 4Gi of memory, and
a limit of 2 CPU and 6Gi (`fleet.compiler.resources`). The address space of
each process of a build is 8G (`fleet.compiler.buildRlimitMem`). The pod gets
`CARGO_BUILD_JOBS` set to the CPU limit, rounded up. A pod lives only while
it builds. Thus the request is near the peak of a large build: one `rustc`
of an AWS SDK crate holds about 3.7 GiB.

These values are the defaults. A package can ask for other values in
`[metadata.build]` of its `package.toml`, up to the caps of
`fleet.compiler.buildCaps`. Its Job then gets those values, and
`CARGO_BUILD_JOBS` and the address space limit follow them. See
[`[metadata.build]`](../../../reference/package-manifest/#metadatabuild).

**The cache.** `CLOACINA_TENANT_COMPILER_CACHE` (chart
`fleet.compiler.cache.kind`) sets where a build keeps the cargo home, the
target folder and the `uv` cache:

| Cache | Kubernetes | Docker |
|---|---|---|
| `volume` (default) | The PersistentVolumeClaim `cloacina-compiler-cache` of the tenant, at `/var/cloacina/cache` (hardened pods only) | The named volume `cloacina-compiler-cache-<deployment>-<tenant>`. The server does not remove it |
| `none` | `emptyDir` volumes: each build is cold | The folders of the image: each build is cold |
| `sccache` | sccache keeps the compiled dependencies in an S3-compatible bucket. The cargo home, the target folder and the `uv` cache are `emptyDir` volumes | sccache keeps the compiled dependencies in the bucket. The folders of the image |

With `volume`:

- Each package has its own target folder,
  `/var/cloacina/cache/target/<package name>`. Two builds of different
  packages do not wait for each other. A new version of a package finds the
  output of the last version. Two builds of the same package run one after
  the other, and each version gets its own library. The time that a build
  waits counts in its `--build-timeout-s`.
- The server makes the claim at the first build of the tenant, keeps it, and
  deletes it with the tenant. Only the first build on a claim is cold.
- The access mode is `fleet.compiler.cache.accessMode`. With
  `ReadWriteOnce` (the default), the build pods of a tenant have a pod
  affinity to each other, so they run on one node. With `ReadWriteMany`, they
  have no affinity.
- The server does not change a claim that exists. A new size or class
  applies after you delete the old claim.
- Nothing prunes the claim. A full claim fails a build with no space left.
- The pod sets `fsGroup` `10001`. Most block storage applies it; some NFS
  drivers do not.

With `sccache`:

:::caution[Single trust only]
Use `sccache` only on a server with single trust (`--single-trust`, chart
`server.singleTrust=true`). All tenants use one object storage key. The
build code of a package (a `build.rs`, a proc macro) can read that key. With
it, the code can read the cache of each tenant and write cache entries under
the prefix of another tenant. A changed entry can put code of one tenant into
the package of another tenant. Without single trust, the server stops at
start, and the chart does not render.
:::

- Set the bucket with `CLOACINA_TENANT_COMPILER_SCCACHE_BUCKET` (chart
  `fleet.compiler.cache.sccache.bucket`). The server stops at start without
  it.
- For a store that is not AWS S3, set the URL of the store with
  `_SCCACHE_ENDPOINT`, with `http://` or `https://`. Without an endpoint, set
  the region with `_SCCACHE_REGION`. With an endpoint, the region is `auto`
  if you do not set it.
- The builds of a tenant write under `<key prefix>/<tenant>/`. The key prefix
  is `_SCCACHE_KEY_PREFIX`, default `cloacina`.
- The server reads the access key and the secret key from
  `_SCCACHE_ACCESS_KEY_ID` and `_SCCACHE_SECRET_ACCESS_KEY`. The chart sets
  them from the Secret that `fleet.compiler.cache.sccache.existingSecret`
  names.
- On Kubernetes, the server copies the keys into a Secret
  `cloacina-compiler-sccache` in each tenant namespace. The pod reads them by
  `secretKeyRef`: they are not in the pod spec. When you remove a tenant, the
  server writes empty values over the keys. With the Docker actuator, the
  keys are in the environment of the container.
- The compiler gives `RUSTC_WRAPPER=sccache`, the `SCCACHE_*` variables and
  the keys to the cargo build only (`--sccache`). The fetch, the provider
  builds and the describe step do not get them.
- sccache does not cache a crate of type `bin`, `dylib`, `cdylib` or
  `proc-macro`, or the run of a build script. Thus the `cdylib` of the
  package and each proc macro compile at each build.
- A store in the cluster needs its CIDR in `fleet.compiler.egressCidrs`. The
  default egress (`internet`) allows TCP 443 to public addresses only.
- The compiler images hold a pinned sccache release.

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
  set when the tenant had no live build.
- The host, port, database and parameters come from
  `CLOACINA_TENANT_COMPILER_DATABASE_URL`, or from the URL of the server.
- The host must resolve from the tenant namespaces. Use a full Service name
  (`<service>.<namespace>.svc.cluster.local`).
- The Secret also holds the [builder key](../security/manage-builder-keys/) of
  the tenant, and the public keys of the trusted authors. The server writes
  them before each build.
- The server writes the key `python-index-url` of the Secret empty. The
  Python index URL is in the package sources Secret, for the fetch container
  only (see below).
- The server writes the URL only when the tenant has no live build. A
  changed host gets to the builds after the live builds of the tenant end.

When the unpack limit (`CLOACINA_MAX_UNPACKED_BYTES`) of the server is not the
default, the server also gives it to each build.

**The metrics.** The server reports `cloacina_builds_running`,
`cloacina_builds_waiting`, `cloacina_build_jobs_started_total` and
`cloacina_build_jobs_failed_total` with the label `reason` (`oom`,
`deadline`, `exit`, `gone`, `refused`). See the
[Metrics Catalog](../../../reference/metrics-catalog/). A build pod binds no
health or metrics port.

### The build role of a tenant

Each tenant has a second PostgreSQL role, for builds only:
`<tenant>$build$<database>`, for example `acme$build$cloacina`. The tenant is in
lower case, and `public` has `public$build$cloacina`. The database is what
`SELECT current_database()` gives. A tenant name cannot hold `$`, so no tenant
role has that name.

The name has a short form when it is longer than 63 bytes. It also has one when
the database name holds a character other than `a-z`, `0-9`, `_` and `-`. The short form is
the first 40 characters of the tenant, `$build$` and 16 hex digits. The digits
are the start of the SHA-256 of the tenant, a zero byte and the database. The
server writes the name to its log when it makes the role (`build role made`).

The server makes the role, and it has these rights and no others:

| Table, in the own schema of the tenant | Rights |
|---|---|
| `workflow_packages` | `SELECT`, `UPDATE` |
| `workflow_registry` | `SELECT`, `INSERT`, `UPDATE` of `stored_at` only |
| `catalog_packages`, `catalog_versions` | `SELECT`, `INSERT`, `UPDATE` |
| `package_providers` | `SELECT`, `INSERT`, `DELETE` |
| `package_artifacts` | `SELECT`, `INSERT`, `DELETE` |
| `__diesel_schema_migrations` | `SELECT` |
| `cloacina_schema_release` | `SELECT` |

The role also has `USAGE` on the schema. The last two tables are for the
schema check at start. The role has no right on another schema, on any table
of `public`, or to create a table. The build role of `public` has these tables
of `public` and nothing else there.

The role belongs to the PostgreSQL server, and its name holds the database. It
has rights in that database only. The role `<tenant>$build` of 0.15 or earlier
does not hold the database: see
[One PostgreSQL server for each deployment](../../../explanation/service/multi-tenancy/#one-postgresql-server-for-each-deployment).

- **When the server makes it.** At tenant create; for each tenant at each
  server start, after the migrations of the tenant; and for `public` at each
  server start. Each time it holds the migration lock.
- **Grants after a migration.** The server gives the grants again after each
  migration of the tenant schema.
- **The password.** The role has no password, so no one can log in. The
  server sets a random password when it starts a build of a tenant that has
  no live build. It writes the URL only into the Secret (Kubernetes) or the
  environment of the container (Docker). On Kubernetes it keeps no copy.
- **A build next to a live build.** The server does not write the Secret
  again while a build of the tenant lives. Thus a new pod reads a password
  that still works. On Docker, the server keeps the URL in memory while the
  tenant has live builds, and gives it to the new container.
- **Rotation.** At each build that starts when the tenant has no live build.
  To rotate now, wait until the builds of the tenant end; the next build sets
  a new password.
- **After an upgrade.** A server of 0.13.0 or later deletes the compiler
  Deployment `cloacina-compiler` of an older server in each tenant namespace.
  It does this at its first tick as leader. On Docker, it removes each
  compiler container of its own database with no `cloacina.build-id` label. A build in progress
  stops. Its row goes back to `pending` and builds again as a Job.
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

### Private package sources: the fetch container

A tenant can fetch from private git hosts, cargo registries and a Python
index (`cloacinactl tenant package-source`). To set them, see
[Set Private Package Sources](../set-private-package-sources/). Before each build, the server
writes the sources into the Secret `cloacina-package-sources` of the tenant
namespace. On Kubernetes, the build Job of a package runs two containers in a
hardened pod (CLOACINA-T-1484):

1. The init container `fetch` runs `cloacina-compiler --build-id <id>
   --fetch-only`. It mounts the Secret `cloacina-package-sources-operator`
   and the Secret `cloacina-package-sources`, both optional, and an `emptyDir`
   in memory at `/var/cloacina/fetch-private`. It reads the operator's Secret
   when it exists, whole, in place of the server's.

   It writes the git, SSH and cargo settings into the folder in memory, and
   unpacks the package. Then it
   downloads what the build needs. For Rust, that is `cargo fetch` of the
   whole graph, git dependencies included. For Python, that is the wheels of
   the lock, into the `uv` cache. No code of the package runs in it.
2. The build container `cloacina-compiler` runs `--build-id <id> --fetch-dir
   /var/cloacina/home/fetch`. It mounts neither Secret and not the folder in
   memory. Thus the credentials are not in its environment and not on its
   file system. cargo fetches offline, from what the fetch downloaded. `uv`
   vendors offline from its cache. Then the build runs the code of the
   package: `build.rs`, proc macros and the describe step.

The two share the home. There the fetch leaves a hand-off: the index URL of
each cargo registry and the Python index URL, without logins.

- **git over HTTPS.** git reads the credential store file of the Secret.
  cargo fetches git dependencies with the `git` program.
- **git over SSH.** SSH uses the key of the host (`IdentitiesOnly`) and the
  `known_hosts` of the Secret only, with `StrictHostKeyChecking yes`. A host
  that is not in `known_hosts` fails the fetch. The compiler image holds
  `openssh-client`.
- **cargo registries.** cargo gets the index, the token and the credential
  provider `cargo:token` of each registry in its environment. The environment
  wins over a cargo settings file, so no file sends a token elsewhere or runs
  a credential program.
- **Python index.** `uv` gets the URL with its login in the fetch, and the URL
  without the login in the build. For `public`, the index of the server is
  the default (`fleet.compiler.python.indexUrl`).
- **A fetch with a credential** uses a cargo home of its own in the home, not
  the shared cache. It runs cargo outside the package folder. Thus it reads
  no cargo setting that build code wrote into the shared cache, and no
  `.cargo/config.toml` of the package. The crates of such a build count
  against `homeSize`, and download at each build.
- **A failed fetch** fails the build. The reason names the Secret and the
  source, and never a credential.

A tenant with no sources gets the two containers too. The server cannot read
the Secrets, so it does not know if the operator's Secret exists. The fetch
then downloads from the public sources, as one container did before.

A maintenance build runs the two containers too. Its fetch
(`--maintenance --fetch-only`) uses the query of the interface pass to list
the packages that the pass may rebuild from kept source. It downloads the
crates of each Rust package. The pass rebuilds no Python package, so the
fetch downloads no wheels.

A failed fetch of one package goes into the hand-off, and the fetch goes on
with the others. The build container (`--maintenance --fetch-dir`) rebuilds
the others offline.

The build container does not rebuild that package. It counts the failed
fetch and sets the time of the next try: after 5, 20, 80 and 320 minutes.
Until then the package is not due, so the server starts no maintenance build
for it. After the fifth failed fetch, the package needs a new publish. The
reason gives the step to fix the source.

A fetch that cannot read the sources Secret writes why into the hand-off.
The build container then puts off each package by 15 minutes. It counts no
failed fetch and marks no package. The end of a check clears the count. A maintenance fetch with a credential puts the crates of
all its packages into one cargo home in the home. Together they count
against `homeSize`.

Not covered: a pod with `hardened=false` and the Docker actuator fetch in
one container with no package sources. The providers a
package declares in `[metadata.providers]`, and the dependencies of a provider
crate, resolve in the build container with no credential. A private host
needs its CIDR in `fleet.compiler.egressCidrs` when the `internet` rule leaves
it out.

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

A build that the server starts gets the `CLOACINA_TENANT_COMPILER_PYTHON_*`
settings of the server as its `CLOACINA_COMPILER_PYTHON_*` variables. All
builds get the same settings, except the index URL. On Kubernetes, only the
fetch container gets an index URL, from the package sources Secret. For the
tenant `public`, that is the index URL of the server, or its own index. Another
tenant sets its own index as a package source (`cloacinactl tenant
package-source`).

The image must hold `uv` and `python3`. To check an image
of your own:

```bash
docker run --rm --entrypoint uv <image> --version
docker run --rm --entrypoint python3 <image> --version
```

With `fleet.compiler.egress` set to `none`, a Python build needs
`python.offline=true` and an image that carries the wheels. The `internet`
rule leaves out an index at a private address: put its CIDR in
`fleet.compiler.egressCidrs`. The server writes the index URL into the
package sources Secret, and into no pod spec and no log.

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
3. If `build_status` is `building`, read the logs of the compiler. For a
   build that the server started on Kubernetes, run
   `kubectl logs -n cloacina-tenant-<tenant> job/cloacina-build-<id>`. If a
   compiler that you started stopped, the sweeper sets the row back to
   `pending` after `--stale-threshold-s` seconds. If the Job of a build does
   not exist, the server sets the row back to `pending` at the next tick.
4. If `build_status` is `failed`, read `build_error`. It holds the end of the
   build output, at most 64 KiB. The version that was active before stays in
   service.

   For a Rust build that has an error block, the compiler leaves out the
   cargo progress lines (`Compiling`, `Downloaded`, `Checking` and others).
   The line after `cargo build failed:` gives their count, for example
   `... 118 progress lines left out`. The error and warning blocks stay.

   Fix the package, give it a new version number and upload it. A new upload
   is the retry.
5. If `build_error` starts with `the build Job failed:`, the Job or its pod
   failed before the compiler wrote a result. The reason follows:

   | Reason | Cause | Do this |
   |---|---|---|
   | `OOMKilled (exit 137), memory limit <limit>` | The pod used more memory than its limit. | Declare a larger `memory_limit` in `[metadata.build]` of the package, up to the cap. Or increase `fleet.compiler.resources.limits.memory` and `buildRlimitMem`. Then publish again. |
   | `DeadlineExceeded: the Job ran longer than <n> s` | The Job passed its deadline. | Declare a larger `timeout_s` in `[metadata.build]`, up to the cap. Or increase `fleet.compiler.buildTimeoutSeconds`. Then publish again. |
   | `<reason> (exit <code>) (retried 2 times)` | The build ended with no result 3 times: the pod was lost, or the compiler stopped with an error. | Read the logs of the Job (step 3) before the server deletes it, and the server log (`builds: a build ended with no result`). Then publish again. |

   If `build_error` starts with `the build was refused:`, the package asks
   for more than a cap of `fleet.compiler.buildCaps`. The operator lowered the
   cap after the upload. Raise the cap, or upload a new version that asks for
   less. If `build_error` starts with `the fetch step with`, the fetch failed:
   see [Set Private Package Sources](../set-private-package-sources/).

   `the build Job ended with no result` means that the Job ended with exit 0
   but did not write the row. The server deletes an ended Job at the next
   tick. The events of the Job stay in
   `kubectl get events -n cloacina-tenant-<tenant>` for a short time.
6. If `build_status` stays `pending` and the server starts the builds, read
   the log of the server. A line `build waits: tenant cap 4` or
   `build waits: cluster cap <n>` names the cap that stops the build. The
   gauge `cloacina_builds_waiting` counts these rows. To start more builds at
   a time, increase `fleet.compiler.maxBuilds`.
7. If `build_status` stays `pending` and you run the compilers, run
   `cloacinactl compiler status` on each replica. If `pending` is above 0 and
   no row is `building`, no compiler runs. The status of a compiler counts
   the packages of its tenant only. `GET /v1/compiler/status` on the server
   (admin key) names each tenant that has a package that waits.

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

`/v1/status` has a `status` field:

| `status` | Meaning |
|---|---|
| `ok` | The compiler builds. The answer has the counts of the tenant. |
| `starting` | The compiler has not read its schema yet. |
| `waiting_for_schema` | The schema of `--tenant-schema` does not exist: the tenant is not created yet, or it was removed. The `error` field has the name. |
| `degraded` | The compiler cannot read its tables. The `error` field has the cause. |

`/health` answers `ok` in each of these states.
