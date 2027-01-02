---
title: "CLI Reference"
description: "The rules of cloacinactl: key schemes, output, exit codes, services, commands and the config file."
sidebar:
  order: 5
---

`cloacinactl` is the command-line interface of Cloacina. It does three things:

- It starts and stops local services (daemon, server, compiler).
- It talks to the HTTP API as a client.
- It edits the local config file `~/.cloacina/config.toml`.

Each command has the form **noun verb**. Four top-level commands have no
verb: `status`, `config`, `admin` and `completions`.

The flags of each command are on generated pages:
[cloacinactl flags](../cloacinactl-flags/),
[cloacina-server flags](../server-flags/),
[cloacina-compiler flags](../compiler-flags/) and
[cloacina-agent flags](../agent-flags/). Each row there names the
environment variable that the flag reads. This page gives the rules that a
flag table cannot show.

## Global Flags

The [global flags](../cloacinactl-flags/#cloacinactl) work before or after
any command.

- `--home` sets the home folder (default `CLOACINA_HOME`, else
  `~/.cloacina`). All paths in the home folder follow it: config, logs,
  packages, sockets, PID files, bootstrap key. The flag wins over
  `CLOACINA_HOME`. `server start` and `compiler start` give the same home to
  the binary that they start.
- `--server` wins over all other server settings. `--api-key` takes the
  [API key schemes](#api-key-schemes) below.
- `--tenant` is the tenant of the commands that act on a tenant. Without it,
  the tenant is `public`.
- `--no-color` has no effect: no command reads it.
- `RUST_LOG` sets the log filter (for example `cloacina=debug`). `-v` /
  `--verbose` replaces it with `debug`.

## API Key Schemes

`--api-key` and the `api_key` field of a profile take these schemes:

| Scheme | Example | Behavior |
|---|---|---|
| Raw | `clk_a1b2c3...` | The API key itself. |
| `env:VAR` | `env:CLOACINA_API_KEY` | Reads the key from the named environment variable. An error if the variable is not set or is empty. |
| `file:PATH` | `file:/etc/cloacina/key` | Reads the first line of the file that is not empty, with no whitespace around it. |
| `keyring:NAME` | `keyring:prod` | Not available: `cloacinactl` refuses it with an error message. |

## Output Formats

| Format | Behavior |
|---|---|
| `table` (default) | Aligned columns, each as wide as its longest value. On a terminal, `cloacinactl` cuts a value longer than 48 characters with `…`. In a pipe or a file, it cuts nothing. The columns come from the keys of the first object, so deeply nested resources do not show well. `execution list` and `execution events` have their own columns. A PRIORITY column has the given priority. When the caller asked for a different one, it also has the asked priority: `3 (asked 1)`. |
| `json` | Pretty-printed JSON, one document for each response. `--json` is the same as `-o json`. |
| `yaml` | YAML, one document for each response. |
| `id` | One ID on each line: the `id` or `name` field of each object. Use it in shell pipelines: `cloacinactl execution list -o id \| xargs -n1 cloacinactl execution status`. |

## Exit Codes

`cloacinactl` uses a fixed set of exit codes, so that scripts can tell the
failures apart:

| Code | Meaning |
|---|---|
| `0` | Success. |
| `1` | User error: bad flags, missing files, failed validation, local I/O failure. |
| `2` | Network or transport failure: the daemon socket does not answer, the HTTP connection is refused. |
| `3` | Resource not found (HTTP 404). |
| `4` | Authentication failure (HTTP 401/403). |
| `5` | The server refused the request (HTTP 4xx/5xx other than 404/401/403). |

## Order of flag, variable and config key

For a setting that has more than one source, the first source that has a
value wins:

1. The flag of the command.
2. The environment variable of the setting.
3. The key of `config.toml`.
4. The default of the program.

`server start` and `compiler start` do not forward a setting that no source
sets. The binary then uses its own default.

`CLOACINA_VAR_<NAME>` is not a setting: `cloacina::var("NAME")` / `var_or` in
Rust and `cloaca.var("NAME")` in Python read it in a workflow. The
`CLOACINA_VAR_` prefix is mandatory.

---

# Service Commands

These commands manage local services:

- `daemon start` runs the daemon **in the foreground, in the same process**. It has no daemonize option.
- `server start` and `compiler start` **exec** the binary of the same name from `PATH`.

Each `start` writes a PID file under `--home` first. `stop`, `status` and
`health` use the same `--home`.

:::caution
Use the same `--home` for `start` and `stop`. With a different `--home`, `stop` does not find the process.
:::

## `daemon`

The daemon is a small local scheduler. It watches folders for `.cloacina`
packages, runs the reconciler, and registers the cron and custom-poll trigger
schedules. Its state is in `~/.cloacina/cloacina.db` (SQLite, WAL mode). The
daemon has no HTTP API and no `/metrics` endpoint. It has a Unix-domain health
socket at `~/.cloacina/daemon.sock`.

It runs Python workflow packages, in a build with the `python` feature (on
by default; the release tarball does not have it). It refuses Rust
packages and packages that declare a computation graph or a reactor. See
[Running the Daemon](../../how-to/embed/running-the-daemon/).

### `daemon start`

[Flags](../cloacinactl-flags/#cloacinactl-daemon-start).

- The daemon always watches the default folder (`~/.cloacina/packages/`). It
  merges the folders of `--watch-dir`, of the config and the default, and
  removes duplicates.
- `--poll-interval` sets the periodic reconcile, the reconcile interval of the
  registry and the cron poll interval. The filesystem watcher finds changes at
  once; the periodic reconcile is the fallback. Without the flag, the daemon
  uses `daemon.poll_interval_ms` of the config, else 500 ms.

The daemon does these steps at start:

1. The daemon makes `~/.cloacina/packages/` and `~/.cloacina/logs/` if they do not exist.
2. It logs to stderr (text) and to `~/.cloacina/logs/cloacina.<date>.log` (JSON, a new file each day).
3. It reads `~/.cloacina/config.toml`, if the file exists, and sets the log level: `debug` with `-v`/`--verbose`, else `RUST_LOG`, else `daemon.log_level`.
4. It opens or makes `~/.cloacina/cloacina.db` (SQLite, WAL mode).
5. It merges the watch folders (default, flags, config).
6. It starts a `DefaultRunner` (cron and trigger schedulers, intervals from the flags and the config).
7. It starts a `FilesystemWorkflowRegistry` on all watch folders.
8. It does a first reconcile, which loads the packages that exist.
9. It opens the health socket at `~/.cloacina/daemon.sock`.
10. It runs the event loop. A filesystem change (after the debounce) starts a reconcile. `--poll-interval` is the periodic fallback.

| Signal | Behavior |
|---|---|
| SIGINT (Ctrl-C) | Graceful stop. The daemon waits for running workflows up to `daemon.shutdown_timeout_s`. Exit 0. |
| SIGTERM | Same as SIGINT. |
| SIGHUP | The daemon reads `config.toml` again, updates the watch folders and starts a reconcile. No restart. |
| A second SIGINT during the stop | The daemon stops at once. Exit 1. |

[Mapping to DefaultRunnerConfig](../configuration/#mapping-to-defaultrunnerconfig)
gives the runner fields that the daemon sets from its flags and its config.

### `daemon stop`

[Flags](../cloacinactl-flags/#cloacinactl-daemon-stop). Reads the PID file of
the daemon and sends SIGTERM (SIGKILL with `--force`). After SIGTERM, it waits
up to 10 seconds for the process to stop. Exit 0 when the daemon stopped, or
when the process was already gone. Exit 1 when there is no PID file.

### `daemon status`

Connects to `~/.cloacina/daemon.sock` and prints a status table: health,
uptime, packages loaded, last reconcile.

### `daemon health`

A short health check through the Unix socket `<home>/daemon.sock`. It prints
`up` or `down`. Exit 0 if the daemon is up, 2 if not. Use it in scripts and
supervisor checks.

## `server`

The HTTP API server (`cloacina-server`), on PostgreSQL. It serves
the [HTTP API](../http-api/) under the `/v1/` prefix, and the probes
`/health`, `/ready` and `/metrics` with no authentication. The name of
`server start` was `serve` in an earlier release.

### `server start`

[Flags of `server start`](../cloacinactl-flags/#cloacinactl-server-start);
[flags of `cloacina-server`](../server-flags/#cloacina-server).

- `server start` **execs the `cloacina-server` binary from `PATH`**, after it
  writes `<home>/server.pid`. The install script installs only
  `cloacinactl`. If you did not install `cloacina-server` (container image or
  cargo), `server start` fails, names the missing program, and leaves no
  `server.pid`. `compiler start` does the same for `cloacina-compiler`.
- `server start` has every flag of `cloacina-server`. A test of `cloacinactl`
  compares the two flag lists.
- It reads `database_url` and the keys of `[server]` from `config.toml`, and
  forwards them. Each flag of `cloacina-server` has a `[server]` key with the
  name of the flag in snake case. The exceptions are `--home`, `--verbose`
  and the base flags (`--bind`, `--metrics-bind`, `--database-url`,
  `--bootstrap-key`, `--require-signatures`).
- `--reconcile-interval-s` and `--log-retention-days` have no environment
  variable.
- It gives the alert webhook URL to the server as the variable
  `CLOACINA_ALERT_WEBHOOK_URL`, not as an argument, because the URL can hold
  a token.
- The signing secret of the alert webhook, `CLOACINA_ALERT_WEBHOOK_SECRET`, is
  an environment variable only. The server process inherits the environment
  of `server start`, so it also gets the variables that are not flags, for
  example `CLOACINA_FLEET_ACTUATOR`.
- At each bootstrap, the server writes the bootstrap key to
  `<home>/bootstrap-key` with mode `0600`, over an older file. The server
  refuses a `--bootstrap-key` value that it used before.

**Default executor.** One setting selects the executor of all tasks: `fleet`
sends each task to the
[execution-agent fleet](../../explanation/service/execution-agent-fleet/).
`default` runs all work on the in-process thread executor, and needs
`--single-trust`. Not set: the server uses `fleet`, or `default` with single
trust. An unknown executor key stops the server at start.

Without single trust, the server runs no tenant code in its process. It loads
each package from the metadata document that its compiler stored, and every
task goes to the agents. With `--default-executor default`, the start then
stops with an error that names `--single-trust`. With `--single-trust`,
packages load in the server process and the server logs a warning at start.
See [Tenant code and the server process](../../explanation/service/security-model/#tenant-code-and-the-server-process).

**Retention.** The retention task deletes stored task output by its own
period (`--task-output-retention-days`), also when the retention of execution
history is off. With `--outbox-acked-retention-s` at its default `0`, the
server keeps the acked `delivery_outbox` rows, and the table grows. See
[Run history retention](../../how-to/service/production-deployment/#run-history-retention).

**Start checks.** These values stop the server at start:

- `--agent-key-rotate-days` below `1`, or not below `--agent-key-lifetime-days`.
- An `--extra-ca-bundle` file that is missing, empty or holds a certificate
  that is not valid. The error names the file.
- `--fleet-task-timeout-max-s` below `--fleet-task-timeout-s`.
- `--fleet-poll-timeout-s` at `0`.
- A `--tenants-file` that the server cannot read, or `--tenants-file-poll-s`
  at `0`. A tenants file that is not valid does not stop the start.
- A `--priority-aging-interval-s` value that is not a whole number.
- A `--task-log-url-template` that does not start with `http://` or `https://`.
- A `--ui-login-methods` list with a method that is not `sso`, `password` or
  `key`, an empty entry, or a method listed twice.

The HTTP listener opens after the database answers and the migrations ran.
`/health` and `/ready` do not answer during the database wait.

### `server stop` / `status` / `health`

These verbs are like the daemon verbs, with these differences:

- `stop` uses the PID file of the server.
- `status` and `health` send `GET /health` to the server of the profile.
- With no profile and no `--server`, `status` prints `server: unconfigured` and exits with code 2.
- `health` exits 0 if the server is up, 2 if not.

## `compiler`

The compilation service (`cloacina-compiler`). It polls the database for
uploaded packages with `build_status = pending`. It compiles their source
into cdylib artifacts, and stores them back in the database.

### `compiler start` / `stop` / `status` / `health`

[Flags of `compiler start`](../cloacinactl-flags/#cloacinactl-compiler-start);
[flags of `cloacina-compiler`](../compiler-flags/#cloacina-compiler).

- Like `server start`, `compiler start` **execs the `cloacina-compiler`
  binary from `PATH`**, after it writes `<home>/compiler.pid`.
- `--bind`, `--metrics-bind`, `--database-url` and the four intervals are
  flags only. `compiler start` forwards `--metrics-bind` only when you set it.
- Each other setting has a `[compiler]` key:
  - Python: `python_platforms` (the flag `--python-platform`),
    `python_version`, `python_index_url`, `python_wheel_dir`,
    `python_uv_cache_dir`, `python_offline`, `uv`.
  - Build: `max_unpacked_bytes`, `tenant_schema`, `build_target`,
    `build_target_package`, `cargo_flags` (the flag `--cargo-flag`),
    `cargo_flags_replace`, `cargo_target_dir`, `vendor_dir`, `dev_workspace`,
    `allow_local_paths` (the flag `--allow-local-path`).
  - Limits: `build_rlimit_cpu`, `build_rlimit_mem`, `build_rlimit_files`,
    `build_rlimit_procs`, `log_retention_days`.
  - WASM plugins: `extra_ca_bundle`.
  - Signatures: `require_signatures`, `verification_org_id`,
    `builder_key_file`.
- `compiler start` gives the package index to `cloacina-compiler` as the
  variable `CLOACINA_COMPILER_PYTHON_INDEX_URL`, not as an argument, because
  the URL can hold a password.
- You cannot give cargo flag additions and a replacement together, by flags
  or by keys. `compiler start` then stops with a message that names both.
- The time limits `--build-timeout-s` and `--describe-timeout-s` of
  `cloacina-compiler` are not flags of `compiler start`. Set their variables,
  which `cloacina-compiler` inherits, or run `cloacina-compiler` yourself. A
  test of `cloacinactl` holds this list. Each new flag of `cloacina-compiler`
  must go into `compiler start` or into this list.
- The one-shot modes `--build-id` and `--maintenance` of `cloacina-compiler`
  are not flags of `compiler start`. `compiler start` runs the service, which
  claims builds itself. See [One-shot modes](#one-shot-modes-of-cloacina-compiler).

See [Run cloacina-compiler in Production](../../how-to/service/running-the-compiler/)
for what each setting does.

`stop` uses the PID file. `status` sends `GET /v1/status`. `health` sends
`GET /health`.

### One-shot modes of `cloacina-compiler`

A build Job (Kubernetes) or a build container (Docker) runs
`cloacina-compiler` in a one-shot mode. The compiler does one task and stops.
It starts no health listener and no metrics listener. It ignores `--bind`,
`--metrics-bind` and `--poll-interval-ms`. You cannot use the two modes
together. You cannot use a one-shot mode with `--build-target`.

- `--build-id <PACKAGE_ID>`: the compiler builds the package row with this
  id, writes `success` or `failed` on the row, and stops.
  - The server sets the row to `building` before it starts the compiler. The
    compiler does not claim a row. If the row is not `building`, the compiler
    does not change it.
  - While the build runs, the compiler writes a heartbeat on the row, as the
    service does (`--heartbeat-interval-s`).
  - If the build takes more time than `--build-timeout-s`, the compiler stops
    it and writes `failed` with the reason "the build timed out after N s".
    No sweeper runs for a build Job, so the compiler writes the result.
- `--maintenance`: the compiler describes each package in service that has
  no metadata document. It checks each package in service for the plugin
  interface of this release. It does the two steps again until no package
  needs them, then stops.

Give `--tenant-schema` and the database URL (`DATABASE_URL`), as for the
service.

| Exit code | Meaning |
|-----------|---------|
| `0` | The compiler wrote the result, or it had nothing to do. A failed build also gives `0`: read the row to see the result. |
| `1` | The compiler cannot open, read or write the database, or the schema of `--tenant-schema` does not exist. |
| `2` | A flag is not correct, for example `--build-id` and `--maintenance` together. |

:::caution
`compiler status` and `compiler health` probe the address in
`[compiler].local_addr` of `config.toml` (default `127.0.0.1:9000`). They do
**not** use the `--bind` of `compiler start`, and a profile has no compiler
address. If you start the compiler on another bind address, give that
address with `--addr`, or set `compiler.local_addr` to it:

```bash
cloacinactl compiler status --addr 127.0.0.1:9001
```
:::

`compiler status` shows the queue of one compiler: the packages of the tenant
that the compiler builds. The `tenant` line names it. For the queue of all
tenants, call `GET /v1/compiler/status` on the server with an admin key.

## `agent`

The agent (`cloacina-agent`) is a separate binary, not a `cloacinactl`
subcommand. Its flags are on [cloacina-agent flags](../agent-flags/#cloacina-agent).
It has **no database connection**. It joins the
[fleet](../../explanation/service/execution-agent-fleet/) of a server. It
registers over REST and opens the delivery WebSocket. It fetches compiled
workflow cdylibs by digest, runs the task and reports the result.

- The tenant scope of its API key sets the tenants whose work the agent can
  get.
- A task goes only to agents of its own pool. A task with no pool goes to
  `default`.
- A memory value that is not above `--reserved-memory` stops the agent at
  start. A `--cpu` value that is not a quantity also stops it. The publish
  check of the server uses the default reserved memory.
- `--warm-worker-max-jobs 1` turns warm workers off.
- The server sends only a cdylib built for the target triple of the agent.
  `--target-triple-override` is mainly for tests of that check.
- Give `--max-unpacked-bytes` the value of the server.

The agent has no HTTP endpoint of its own. To see what it does, read its logs
and the fleet metrics of the server (`cloacina_fleet_*`). See
[Deploy an execution-agent fleet](../../how-to/service/deploy-an-execution-agent-fleet/).

---

# Client Commands

These commands talk to a running `cloacina-server` over HTTP. They use the
global `--profile`, `--server`, `--api-key` and `--tenant` flags. All of
them need authentication, except where this page says otherwise.

## `package`

[Flags](../cloacinactl-flags/#cloacinactl-package). `package new`,
`build`, `validate` and `pack` are local only: they do not contact the
server.

### `package new`

Makes a package source tree in the standard layout. All three kinds
(`workflow`, `graph`, `cron`) are available for both languages. `cron` makes a
workflow with a cron trigger (`#[trigger(on, cron)]` in Rust,
`@cloaca.trigger(on=..., cron=...)` in Python).

### `package build`

Exit 1 on missing files or a failed build. What it does depends on
`[metadata].language`.

**Rust.** It runs `cargo build` in `<DIR>`. The folder must have a
`Cargo.toml` and a `package.toml`. With `--release`, it builds the release
profile. The default is debug. The other flags have no effect.

**Python.** It locks the dependencies of the package:

1. It reads `[project].dependencies` of `<DIR>/pyproject.toml`.
2. It writes the pinned versions and hashes to `<DIR>/requirements.lock`.

It does not fill `vendor/`: the compiler vendors the dependencies of the lock
file when you publish the package. With `--vendor`, it also installs the
wheels of each target platform into `<DIR>/vendor/<platform>/`. It then
writes the Python version and the platforms into `[metadata.vendored]` of
`package.toml`. The compiler uses such a package as it is.

With no `pyproject.toml` or no dependencies, it prints that there is nothing
to lock, and exits 0. It needs `uv` on `PATH` (or its path in `CLOACINA_UV`),
except with `--locked` and no `--vendor`. `--vendor` does not go with
`--no-lock`, and `--arch` does not go with `--platform`.

The build fails in these cases:

- `uv` is not on the system. The error tells how to install it.
- `requires_python` excludes `--python-version`.
- `--locked` is on and there is no `requirements.lock`.
- Without `--vendor`: the compiler would refuse the lock file. It holds an option, a URL or a path, or it does not pin a dependency of `pyproject.toml`.
- Without `--vendor`: `requirements.lock` changed while `vendor/` holds the folders of an earlier `--vendor` build.
- With `--vendor`: a dependency has no wheel for a target. The error names it.
- With `--vendor`: `vendor/` holds an entry that is not a platform folder.

### `package validate`

Checks a package (a source folder or a `.cloacina` archive) against the
standard format, with no upload. It checks these things:

- The resolved manifest (closed schema).
- The language layout: Rust `Cargo.toml` and `src/lib.rs`, or the Python `workflow/` tree.
- Two triggers with one name. The check reads the modules of a Rust crate, and each Python module on its own.
- Known errors: `__WORKSPACE__` placeholders that are still there, `#[computation_graph]` or `ComputationGraphBuilder` without `graph_name`, and a cron trigger that is also in `#[workflow(triggers = ...)]`.
- The paths that the package names, and the keys that a `Cargo.toml` takes from a `[workspace]`. The command refuses a path or a key that needs a file outside the package folder (exit 1). An absolute path gets a warning on stderr: only the compiler knows if its operator allows the folder. [One folder](../../how-to/service/creating-your-first-package/#one-folder) gives the rule. `package build` does this check too.
- The computation graphs in the source of a Python package. A graph that [does not run](../../how-to/embed/packaging-python-workflows/#one-graph-in-each-package) gets a warning on stderr.

For a Python package, it also checks the Python environment:

- `requires_python` must allow the Python that runs the package.
- The vendored dependencies must be for the same `major.minor`.
- Each platform of `[metadata.vendored]` must have its `vendor/<platform>/` folder.

The Python that runs the package is `--python-version` when you give it.
Else it is `[metadata.vendored].python_version`, else `3.11`.

A package with a `vendor/` folder carries its dependencies. Without one, the
dependencies in `pyproject.toml` need a `requirements.lock` that pins each of
them, with only pinned versions with hashes. These are the checks of the
compiler. `package pack` runs them too.

The command refuses a package that unpacks to more than
`--max-unpacked-bytes`. For a source folder, it adds up the sizes of the
files that `package pack` archives, with the files that a symbolic link
names. For an archive, it unpacks the archive. Give the value of the server
and the agents.

### `package pack`

Packs the source folder into a `.cloacina` archive: a tar and bzip2
**source** archive, with no compiled artifacts. The default of `--out` is
`<name>-<version>.cloacina` in the current directory. The command runs the
checks of `package validate` first. It prints the path of the archive as the
one line on stdout.

The archive holds the package folder only. The command follows each symbolic
link in the folder: the archive holds a copy of the files that the link
names. A link that leaves the package folder gets a warning on stderr with
its target.

The archive does not hold `target`, `.git`, empty folders or `*.sig` files.
A `*.sig` file of the folder gets a warning on stderr. The command refuses a
file name that is not UTF-8 or that has a backslash.

Before the command writes the archive, it does the checks of the upload: the
version, the files and the unpacked size. A refused package leaves no archive.

`--sign <KEY_FILE>` signs the package and writes the signature into the
archive, as the file `package.sig`. It is an Ed25519 signature over the
digest of the files of the package. See
[The file package.sig](../package-signing-api/#the-file-packagesig).

The key file is an Ed25519 private key in PKCS#8 PEM, with no encryption, as
`openssl genpkey -algorithm ed25519` writes it. On Unix, the command refuses
a key file that the group or others can read: give it mode `600`. The
command reads the key on this machine and sends it nowhere. The command exits
1 and writes no archive in these cases:

- The file does not exist.
- The file has wider permissions.
- The file is not such a key.

When the package folder is in a git checkout, the command writes
`[metadata] source` into the `package.toml` of the archive, for Rust and
Python packages. The command runs `git` to get the fields:

- `repository`: the URL of `origin`, else of the first remote. The command
  removes a `user:password@` or `token@` part.
- `commit`: `HEAD`.
- `path`: the package folder from the repository root, `.` for the root.
- `dirty`: `true` when `git status --porcelain` shows a change.

The command does not change a `source` that `package.toml` already has.
Outside a checkout, or with `--no-source`, the archive has no source. A
server before 0.13 refuses a package with a source. See
[`[metadata] source`](../package-manifest/#metadata-source).

### `package publish`

Does `build`, then `pack`, then `upload`. It takes the flags of `package
build`. A publish of a Python package writes its lock file, and the compiler
vendors the dependencies. To put the dependencies in the package, add
`--vendor`. For a package whose `vendor/` you fill yourself, add `--no-lock`.

`--sign <KEY_FILE>` signs the package as `package pack --sign` does. The
command checks the key file and the version before the build starts. Without
`--sign`, the package has no signature, and a server that requires signatures
refuses it with `403 signature_required`.

The command records the source of the package as `package pack` does.
`--no-source` turns it off.

### `package upload`

Sends a `.cloacina` archive as a multipart POST to
`/v1/tenants/<tenant>/workflows`.

- The signature of a signed package is in the archive, so the upload has one
  file.
- The server checks the signature of an archive that has one. See
  [Require signed packages](../../how-to/service/require-signed-packages/#how-the-server-checks-an-upload).
- The active version stays active until the build of the new one succeeds. A
  failed build leaves the old version active.
- You can upload a version one time. The server refuses a second upload of a
  version whose build failed with `Package already exists`. Raise the version.
  The same files again while the build of the version waits or runs give the
  same package ID.
- The server refuses a version that a release before 0.16.0 stored, also with
  the same files. Raise the version.
- The server holds the executions of the package to the
  [priority](../../explanation/priority/#the-limit-of-a-publisher-and-of-a-creator)
  limit of the uploader. When the limit is not 0, `package upload` and
  `package publish` print the `priority_notice` of the answer on stderr as
  `warning: …`.
- The warning is not an error: the upload succeeded. A key of the role
  `write` has the limit 5, so each upload with such a key prints the line.

### `package list`, `versions`, `activate`, `delete`

- `--filter` is a substring match on the package name, on the client.
- `--needs-new-build` shows only the packages that need a new publish. There
  are two causes:
  - A release before 0.16.0 stored the version, for Rust or for Python. The
    version [does not run](../troubleshooting/#is-from-a-release-before-0160).
  - A Rust package has a build for a plugin interface that the server does not
    load. A rebuild of it from kept source still has the old interface.
- Each row of `--needs-new-build` names the version, the cause and the step to
  take. `BUILT FOR` is the interface of the build. `LOADS` is the interface that
  the release loads. With `--all-tenants` (platform admin key), the list covers
  each tenant.
- `BUILT FOR` also shows the interface of a library that an older fidius
  version built, such as a package built against the 0.12 crates. When the
  command cannot find the interface of the library, `BUILT FOR` is `?` and the
  reason says so. See
  [Upgrade across a plugin interface change](../../how-to/constructors/consume-a-provider/#after-a-release-that-changes-the-plugin-interface).
- `package versions` lists each stored version, newest upload first. The
  `STATE` column has the [version states](../http-api/#package-versions):
  `active`, `loading`, `not loaded`, `pending`, `building`, `failed`,
  `superseded`, `skipped` or `abandoned`. `loading` and `not loaded` are the
  version in service, by its [load status](../http-api/#load-status). A row
  with a `load_error` has a `reason:` line under it too.
  The `build_error` of a `skipped` row gives the reason. A row
  with a `build_error` has a `reason:` line under it. The line gives the error
  of a failed build. Or it gives the reason that the server refused the
  version at load, for example a computation graph that does not load. A refused version has
  build status `failed` and stays out of service.
- A `warning:` line under a row of `package versions` is a fault that the build
  found and did not refuse. An example is a graph of a Python package that does
  not run. A version that an older compiler built has no such line.
- The `SOURCE` column of `package versions` shows the first 12 characters of
  the commit of the version. `+dirty` follows when the working tree had
  changes that are not in a commit. A version with no source shows `-`.
  `-o json` gives the whole `source`.
- `package versions` takes the package name (`smp-probe`), not the workflow
  name (`smp_probe`). For a workflow name, the error names the package that
  holds the workflow. Exit code 3.
- `package activate` makes an earlier built version active, with no rebuild.
  Use it to go back after a bad release. Running executions stay on their
  version. Exit code 5 when the version does not exist or has no build, or
  when a release before 0.16.0 stored it.
- `package delete` finds the package by its ID, then deletes its name and
  version.

## `constructor`

[Flags](../cloacinactl-flags/#cloacinactl-constructor-package).
`constructor package` packs a `#[constructor]` **provider** crate into a
`.cloacina` provider archive. Providers are the plugin crates that
`constructor!(from = "provider@version", ...)` nodes use. It builds with cargo
and does not contact the server.

- `--sign-key` takes an Ed25519 secret key of 32 raw bytes, and writes
  `package.sig` into the archive. This is not the `--sign` of a workflow
  package, which takes a PKCS#8 PEM key file and writes a `.sig` file.
- Without `--native`, the command builds a WASM component for the target that
  the crate's `[package.metadata.cloacina] wasm-target` names:
  `wasm32-wasip2` (the default) or `wasm32-wasip3`.
- `--native` packs a **native host cdylib** provider in place of a sandboxed
  WASM component. Native providers run in the process with full
  trust and no sandbox: the capability grants are advice only, not limits.
  The crate must declare a `native` cargo feature, and fidius-core and
  fidius-macro host dependencies. The command prints the trust tier on
  stderr.

## `workflow` and `execution`

[Flags of `workflow`](../cloacinactl-flags/#cloacinactl-workflow);
[flags of `execution`](../cloacinactl-flags/#cloacinactl-execution).

- `workflow run --context` takes the path of a JSON file, or `-` for stdin.
  The default is `{}`. The command checks the JSON before it sends it, and
  prints the execution ID.
- When the server lowers a `--priority` to the limit of the key, the command
  prints `warning: priority N was asked for and priority M was given …` on
  stderr.
- `execution list` has a default limit of 50 (server maximum 1000). The
  table has the column `ORIGIN`: `manual`, the schedule that started the
  execution (`cron <trigger name or expression>`, `trigger <name>`,
  `backfill`), or `-`. The JSON output has the full rows.
- The table of `execution events` has the columns `SEQ`, `CREATED_AT`,
  `EVENT_TYPE`, `TASK_NAME`, `ATTEMPT` and `DATA`. `ATTEMPT` is the attempt
  number in the data of the event: a `task_retry_scheduled` row has the
  number of the next attempt. The `DATA` of that row has the `error` of the
  attempt that failed. `DATA` is the other data of the event, as `key=value`. On a terminal, the
  command cuts only `DATA`.
- `execution events --follow` shows live events over the WebSocket delivery
  of the server, until you stop it. You cannot use `--since` with `--follow`.
- `execution output <ID> <TASK_ID>` takes the `id` of the task in the task
  list of the execution. The table format prints a header line for each
  attempt, and the text as it is. See
  [The end of a task's output](../../how-to/service/find-a-tasks-logs/#the-end-of-the-output-of-a-task).
- `execution context <ID>` prints the context values of the execution, and
  the context that each task returned. `--task NAME` keeps the tasks whose
  name ends with `NAME`. The table format prints a header line for each
  context, then its values as JSON. The server redacts secret values and
  gives no values for a context over 1 MiB. See
  [Execution context](../http-api/#execution-context).

## `instance`

[Flags](../cloacinactl-flags/#cloacinactl-instance). An instance binds
parameter values to a workflow under a name, with an optional cron schedule.

- The instance name is unique for each workflow. Without `--cron`, the
  instance never fires by itself. `--catchup` and `--max-active-runs` need
  `--cron`.
- The command reads a `--param` value as JSON when it parses (`count=5` is
  the number 5), else as a string. `--params` reads a JSON object file (`-`
  for stdin); `--param` wins on a conflict.
- A delete leaves running executions to continue.

## `graph`, `reactor`, `accumulator`

[Flags of `graph`](../cloacinactl-flags/#cloacinactl-graph),
[`reactor`](../cloacinactl-flags/#cloacinactl-reactor) and
[`accumulator`](../cloacinactl-flags/#cloacinactl-accumulator). A graph is the
unit of scheduling. A reactor is a trigger node in a graph, and it can also be
in a package with no graph. For a manual fire or inject, the server converts
the typed JSON to the boundary encoding.

- `reactor list` shows each reactor with its health, its fires, its owner
  agent, its epoch and the time of the last report. When that report is stale,
  the last known health is under the row. When an agent cannot run a reactor, the reason and the time of the
  next try are under its row
  ([Reactor health states](../../how-to/computation-graphs/computation-graph-health/#reactor-health-states)).
- `reactor force-fire` fires the reactor with its **current** cache.
- `reactor fire` replaces the cache with the typed inputs, then fires. Each
  `--input` (repeatable, required) is `source=<json>`. It is a full replace,
  with no partial merge.
- The command reads `--input`, `--event` (of `accumulator inject`) and
  `--event` (of `trigger fire`) as JSON, or as a JSON string if the value is
  not valid JSON. Thus `--input note=hello` works with no quotes.

## `tenant` (admin)

[Flags](../cloacinactl-flags/#cloacinactl-tenant). Needs a key with the admin
role.

- `tenant create` makes a new Postgres schema for the tenant. The server
  **never returns** the database password.
- `tenant pool set` makes the pool, or replaces its settings with exactly the
  given ones. A setting that you do not give goes back to the default of the
  server. `--egress` is `CIDR` or `CIDR=PORT[/PROTOCOL][,PORT...]`
  (`198.51.100.0/24=443,53/UDP`). `--secret-env NAME` and
  `--secret-file NAME[=PATH]` name Kubernetes Secrets of the tenant
  namespace for the pods; `--no-tenant-env` leaves out `cloacina-tenant-env`
  ([Give a pool its own
  Secrets](../../how-to/service/deploy-an-execution-agent-fleet/#give-a-pool-its-own-secrets)).
  `--file <PATH>` (`-` for stdin) sends a JSON object in place of the flags.
- The server refuses `tenant pool delete` while the pool has agents: run
  `set --agents 0` first, and wait. For `default`, it clears the settings.
- `tenant settings get <tenant>` shows the
  [settings of the tenant](../http-api/#tenant-settings).
  `tenant settings set <tenant> --refuse-dirty-packages true|false` sets a
  setting; a setting that you do not give keeps its value. A tenant admin of
  the tenant, or a platform admin, reads and sets them.
- `tenant package-source list|set|remove <tenant>` reads and sets the
  [package sources of the tenant](../http-api/#package-sources).
  `set <tenant> <name> --kind git-https|git-ssh|cargo-registry|python-index`
  takes `--host`, `--url` and `--username`. It reads each credential from a
  file: `--token-file`, `--password-file`, `--private-key-file` and
  `--known-hosts-file` (`-` for stdin, one of them at most). No flag takes a
  credential on the command line. `remove` asks for a confirmation, unless
  you give `--force`.
- `tenant delete` starts the teardown steps of the
  [tenant delete](../http-api/#delete-v1tenantsschema_name).
- `pool delete` and `tenant delete` ask for a confirmation, unless you give
  `--force`.
- `tenant list` and `tenant pool list|get` show `MANAGED_BY`: `file` for a
  tenant or a pool that the [tenants file](../http-api/#the-tenants-file)
  declares, else `api`. The server refuses a write to a declared tenant or
  pool, and the command prints the message of the server.

## `tenants-file` (admin)

`tenants-file status` prints the
[state of the tenants file](../http-api/#the-tenants-file) of the server. It
gives the file, the outcome of the last pass, the applied digest and its
time, and the errors. A table gives each declared and undeclared tenant and
pool. It needs a platform admin key.

## `audit` (admin)

[Flags](../cloacinactl-flags/#cloacinactl-audit-list). Reads the
[audit record](../../how-to/service/security/audit-record/) of the tenant of
the profile, newest first, with a tenant admin key. `--all-tenants` reads all
tenants and the platform actions, with a platform admin key. `--actor`
matches a key ID, a key name or a login identity. When more rows exist, the
command prints the `--cursor` value of the next page on stderr.

## `key`

[Flags](../cloacinactl-flags/#cloacinactl-key).

- `key create` makes a `read` key by default. `--platform-admin` makes a
  platform admin key (no tenant, role `admin`, `is_admin = true`). You cannot
  use it with `--role`.
- **The table mode shows the plaintext key one time only.** The JSON mode
  returns it in the body with no warning. Save it: you cannot get it again.
- Without `--tenant`, `key create`, `key list` and `key revoke` use the
  **global** `/v1/auth/keys` routes. Only platform admin keys can use them,
  and `key create` then makes a key of `public`.
- With `--tenant <TENANT>`, they use the routes of that tenant. An `admin` key
  of the tenant or a platform admin key can call them.
- `key set-priority` sets or clears the highest priority that a key of the
  tenant can set. The limit cannot be better than the limit of the caller
  (`403`).
- `key revoke` asks for a confirmation, unless you give `--force`. The server
  refuses to revoke the last live platform admin key (`409`).

## `trigger`

[Flags](../cloacinactl-flags/#cloacinactl-trigger). `trigger list` gives the
cron and custom-poll trigger schedules together. `<NAME>` is the trigger
name, or the name of the workflow that it fires. A pause does not disable or
delete the trigger.

After a resume, the catch-up policy of a cron trigger
decides about the fires in between. With `skip` (the default) they start one
execution. With `run_all` each one starts its own.

`trigger fire` fires every workflow of the trigger, and the server marks the
executions as `manual`. It does not start a paused workflow: `skipped_paused`
in the output names it. The server refuses the fire (`409 workflow_paused`)
when every workflow of the trigger has a pause. `not_started` in the output
names each other workflow that did not start, with the reason. A fire that
starts no workflow is an error.

## `backfill`

[Flags](../cloacinactl-flags/#cloacinactl-backfill). A backfill runs a
workflow one time for each fire time of a cron expression, from a start to an
end, oldest first. See
[Load History with a Backfill](../../how-to/service/load-history-with-a-backfill/).

- The range includes both ends. `--interval <TIME>` is one interval: the same
  as `--start` and `--end` with that value.
- Without `--cron`, the backfill uses the cron schedule of the workflow, when
  it has exactly one.
- `--param` and `--params` work as for `instance create`.
- The command prints a priority above your limit as a warning.
- `create`, `cancel` and `retry` need a key with the `write` role. `list` and
  `inspect` need `read`.

## `secret`

[Flags](../cloacinactl-flags/#cloacinactl-secret). Encrypted
[secrets](../../explanation/service/secrets/) of a tenant. These commands need
a tenant **admin** key, and the server must have `CLOACINA_SECRET_KEK` (else
the routes answer `503`). See [Manage Secrets](../../how-to/service/manage-secrets/).

- You never give a field **value** on the command line. Each `--field`/`-f`
  names a value source: a file (`NAME=@path`), stdin (`NAME=-`, one field
  only), or a prompt (`NAME` or `NAME=?`). The command refuses a literal
  `NAME=value`.
- `secret rotate` replaces the full field map. The next fire sees the new
  value.
- Reads never show values.
- `secret delete` asks for a confirmation, unless you give `--force`.

---

# Singleton Commands

## `trusted-key`

[Flags](../cloacinactl-flags/#cloacinactl-trusted-key). The keys that a tenant
trusts for [package signing](../../how-to/service/security/package-signing/).
These commands need a tenant **admin** key. A platform admin key names the
tenant with `--tenant`.

- `trusted-key add` takes exactly one of `--pem-file` (a PEM public key) and
  `--public-key` (64 hexadecimal characters). It prints the `id` and the
  `fingerprint` of the key.
- A revoked key stays in the list. You cannot add it again.
- `trusted-key revoke` asks for a confirmation, unless you give `--force`.

## `status`

Runs `daemon status`, then `server status`, then `compiler status`, and
prints the three parts. Each part runs, also when a part before it fails.

The exit code is 0 when the server and the compiler are healthy. Else it is
2. A part is not healthy when it has no URL, does not answer, or answers with
an error status. The error on stderr names the parts that are not healthy. A
daemon that does not run does not change the exit code.

## `config`

[Flags](../cloacinactl-flags/#cloacinactl-config). Manages the local config
file `~/.cloacina/config.toml`.

- A key of `config get`, `set` and `list` is a dotted path. `set` keeps the
  types: integers stay integers, booleans stay booleans, and arrays take
  comma-separated values. `set` makes the config file if it does not exist.
- `config profile set` adds or replaces a profile. `--api-key` takes the
  [API key schemes](#api-key-schemes). The global `--tenant` stores a tenant
  in the profile. `--default` also makes it the default profile.
- `config profile list` shows the name, the server URL, the tenant (`-` for
  none) and the key of each profile, and marks the default profile with `*`.
  `config profile delete` clears `default_profile` when it deletes the
  default profile.

## `admin`

`admin cleanup-events` deletes execution event records older than
`--older-than` (default `90d`). The duration combines `d`, `h`, `m` and `s`
(for example `7d12h`, `1d2h30m45s`), in any case. It must be more than zero.
`--dry-run` reports what the command would delete, and deletes nothing.

With the global `--tenant <NAME>`, the command cleans the events of that tenant's
schema only, with the tenant's server role (`<NAME>$server$<database>`). It needs
PostgreSQL and the admin database URL. With no `--tenant`, or with
`--tenant public`, the command cleans the default schema.

## `completions`

`cloacinactl completions <SHELL>` prints a shell completion script to stdout,
for `bash`, `zsh`, `fish` or `powershell`. Write it to the completion folder
of your shell, or source it from your rc file.

---

# Configuration File

The file is `~/.cloacina/config.toml` (or `<home>/config.toml` with
`--home`). It belongs to `cloacinactl`: the daemon reads it, and
`server start` and `compiler start` forward its keys. The `cloacina-server`
binary reads no config file. The file is optional, and all fields have
defaults. The parser **refuses unknown fields** (`deny_unknown_fields`).

:::caution
With no file, `cloacinactl` uses the defaults and gives no message.
A parse error stops each `cloacinactl` command that reads the file. One
unknown key is a parse error. The command writes the file, the key and the
line to stderr and exits with code 1. `config set` and
`config profile set|use|delete` do not change a file that they cannot read.
A running daemon that gets `SIGHUP` with a bad file logs the error and keeps
its settings.
:::

```toml
# Database URL of the commands that need it (admin, server start, compiler start).
database_url = "sqlite:///path/to/cloacina.db"

# The profile to use when there is no --profile.
default_profile = "prod"

# Profiles: a server and an API key each, and an optional tenant.
[profiles.prod]
server = "https://api.example.com"
api_key = "env:CLOACINA_API_KEY"   # or "raw-key", "file:/path"
# tenant = "acme"                  # the tenant when there is no --tenant

[daemon]
poll_interval_ms = 500              # Periodic reconcile and cron poll interval;
                                    # `daemon start --poll-interval` wins
log_level = "info"                  # Log level or RUST_LOG filter; RUST_LOG
                                    # and `-v`/`--verbose` win
shutdown_timeout_s = 30             # Graceful drain time of a stop
watcher_debounce_ms = 500           # Debounce of the filesystem watcher
trigger_poll_interval_ms = 1000     # Base interval of custom-poll triggers
# cron_max_catchup = 100            # Most missed fires of one claim of a
                                    # run_all cron schedule; not set: the
                                    # default of the runner (100)
cron_recovery_interval_s = 300      # Interval of the cron recovery sweeper
cron_lost_threshold_min = 10        # Minutes before cron recovery treats a
                                    # started execution as lost

# `compiler status` and `compiler health` probe `local_addr`.
# `compiler start` forwards the other keys (see `compiler start` above).
[compiler]
local_addr = "127.0.0.1:9000"
# python_platforms = ["aarch64-linux", "x86_64-linux"]
# cargo_flags = ["--locked"]        # or cargo_flags_replace, not both

# More package folders for the daemon (~ expansion supported).
[watch]
directories = ["~/my-workflows", "/opt/cloacina/packages"]

# `server start` forwards each key: the snake_case name of a server flag.
[server]
# default_executor = "fleet"        # "fleet", or "default" (in process) with single_trust
# run_history_retention_days = 30   # 0 keeps the execution history for ever
# fleet_task_timeout_s = 600
# alert_webhook_url = "https://alerts.example.com/hook"
# alert_webhook_events = ["failed", "cancelled"]
# cors_allowed_origins = ["https://ops.example.com"]
```

`server start` and `compiler start` do not forward an empty list
(`alert_webhook_events`, `cors_allowed_*`, `python_platforms`, `cargo_flags`, `allow_local_paths`).

## Profile Resolution

The server settings resolve in this order, highest first:

1. The `--server` and `--api-key` flags of the command.
2. The profile of `--profile <name>`.
3. The profile of `default_profile`.
4. An error: "no server/key configured."

The tenant resolves in the same order: `--tenant`, then the `tenant` of the
profile. With neither, the tenant is `public`.

In a profile, the API key has one of the schemes `raw`, `env:`, `file:` or
`keyring:`. See [API Key Schemes](#api-key-schemes).

---

# File Locations

The `~/.cloacina/` folder (or the folder of `--home`) holds:

```text
~/.cloacina/
├── config.toml                     # Configuration file
├── cloacina.db                     # SQLite database (daemon)
├── bootstrap-key                   # Bootstrap platform admin key of the server, mode 0600
├── daemon.sock                     # Health socket of the daemon (Unix domain socket)
├── daemon.pid                      # PID file of the daemon (used by `daemon stop`)
├── server.pid                      # PID file of the server
├── compiler.pid                    # PID file of the compiler
├── packages/                       # Default watch folder of the daemon
│   └── *.cloacina                  # Packages that the daemon finds
└── logs/
    ├── cloacina.<date>.log         # Daemon logs (JSON, a new file each day)
    ├── cloacina-server.<date>.log  # Server logs (JSON, a new file each day)
    └── compiler.<date>.log         # Compiler logs (a new file each day)
```

# See Also

- [HTTP API Reference](../http-api/): the rules of the server API.
- [Configuration Reference](../configuration/): `DefaultRunnerConfig` and `DefaultRunnerBuilder`.
- [Environment Variables Reference](../environment-variables/): the variables that no flag reads.
- [Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/): how the daemon handles cron schedules.
- [The reconciler](../../explanation/service/reconciler-pipeline/): what the reconciler of the daemon does with a new package.
