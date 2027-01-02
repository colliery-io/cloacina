---
title: "Troubleshooting"
description: "Solutions to common problems when using Cloacina"
sidebar:
  order: 56
---

This page lists common problems of Cloacina, in groups. Each entry gives the
symptom, the cause and the fix.

---

## Database

### Migrations or schema errors at startup

**Symptom:** `Database connection failed: connection refused`, or the runner
does not start, or it reports a missing table.

**Cause:** the PostgreSQL service does not run, the SQLite file path is
wrong, or the database URL points to the wrong database. A runner from
`DefaultRunner::with_database(...)` does not run migrations: the caller must
migrate first.

**Fix:**

1. Make sure that the database runs (`pg_isready -h localhost -p 5432`), or
   that the SQLite file path exists and is writable.
2. Make the runner with `DefaultRunner::new` or `DefaultRunner::builder()`.
   These run the migrations at startup.
3. With `DefaultRunner::with_database(...)`, migrate the schema first. For a
   tenant schema, `DatabaseAdmin::create_tenant` runs the migrations.

### "database is locked" with SQLite

**Symptom:** `database is locked`. Operations on SQLite fail from time to
time.

**Cause:** SQLite allows only one writer at a time. Cloacina sets
`journal_mode=WAL` and `busy_timeout=30000` on each connection, so a writer
waits up to 30 seconds. If two processes write to one SQLite file, the wait
can still end with this error.

**Fix:** run one runner on one SQLite file, and give each test process its
own file. For more than one runner, use PostgreSQL.

### All connections of the pool are in use

**Symptom:** requests or task executions hang, or fail with
`Connection pool error: ...`.

**Cause:** `db_pool_size` is too small for the concurrency, long transactions
hold connections, or task code keeps connections.

**Fix:**

1. Increase `db_pool_size` (default 10; on SQLite the pool size is always 4).
   Make the pool larger than `max_concurrent_tasks`: the scheduler, the stale
   claim sweeper and the reconciler also use connections.
2. Do not hold a database connection across an `await` in task code.
3. To see the pool activity, set `RUST_LOG=deadpool=debug`.

### Tasks stay in "Running" after a runner stops

**Symptom:** tasks stay `Running` for a long time. The logs can show
`mark_failed FAILED after retries — task row stays Running until the stale-claim sweeper recovers it; workflow completion is delayed`.

**Cause:** a runner stopped (a crash or `SIGKILL`) while it held task claims.
The claim stays on the task row until the stale claim sweeper releases it.

**Fix:**

1. Wait for the sweeper. It runs each `stale_claim_sweep_interval` (default
   30 seconds). It releases a claim whose heartbeat is older than
   `stale_claim_threshold` (default 60 seconds), and sets the task back to
   `Ready`. After its start, it waits one `stale_claim_threshold` before it
   releases claims.
2. To find stale claims faster, set lower values. `stale_claim_threshold`
   must be greater than `heartbeat_interval` (default 10 seconds), or
   `build()` returns an error.
3. If `claimed_by` of the row is empty, wait 48 hours or cancel the run. The
   sweeper sets such a task to `Failed` 48 hours after its last write. Version
   0.15.0 and before can leave such rows.
4. Use a new database for each test run of packaged workflows. Old state of
   an earlier run gives wrong failures.

---

## Runtime errors

### "Workflow not found" after registration

**Symptom:** `Workflow not found: my_workflow` or
`Workflow not found in registry: my_workflow`.

**Cause:** another runner holds the workflow, or the reconciler has not
loaded the package yet. Or the name at execution is not the registered name.

**Fix:**

1. Wait for the reconciler: it runs each `registry_reconcile_interval`
   (default 5 seconds). Keep `registry_enable_startup_reconciliation` on (the
   default), so that the runner loads the packages before it takes work.
2. Use the exact registered workflow name.
3. Read the reconciler logs: `RUST_LOG=cloacina::registry::reconciler=debug`.

### A task panics

**Symptom:** `thread 'tokio-runtime-worker' panicked at ...`.

**Cause:** the executor does not catch a panic in a task with `catch_unwind`.
A panic gives no `TaskError`, so the retry policy does not apply.

**Fix:** return a `TaskError`, do not panic. If the task calls synchronous
code that can panic, wrap it in `std::panic::catch_unwind(AssertUnwindSafe(..))`
and map the error to `TaskError::ExecutionFailed`. In a Python task, raise an
exception.

### Context serialization errors

**Symptom:** `Serialization error: invalid type: ...` or
`Context error in task my_task: ...`.

**Cause:** the context holds `serde_json::Value` values. A value that JSON
cannot represent fails: byte arrays, closures, types without `Serialize` and
`Deserialize`, and `NaN` or infinite floats.

**Fix:** derive the Serde traits on each type and use `insert_as`. Encode
binary data as base64. Check floats for `NaN` and infinity. In Python, use
only `str`, `int`, `float`, `bool`, `None`, `dict` and `list`. Change a
`datetime` with `isoformat()`, and a numpy array with `tolist()`.

### Task timeout or workflow timeout

**Symptom:** `Task timeout: my_task exceeded 300s` or
`Workflow timeout after 3600s`.

**Cause:** the default task timeout (`task_timeout`) is 300 seconds; a task
with its own time limit uses that limit. The default workflow timeout
(`workflow_timeout`) is 3600 seconds. It applies only to the wait of the
blocking `execute()` call, not to `execute_async`.

**Fix:** increase `task_timeout` or `workflow_timeout` in
`DefaultRunnerConfig::builder()`. `workflow_timeout(None)` removes the
workflow timeout. Or divide a long task into smaller tasks.

### A workflow does not progress

**Symptom:** an execution runs, but its tasks stay `Pending`.

**Cause:** Cloacina finds dependency cycles at compile time and at validation
(`ValidationError::CyclicDependency`, `Circular dependency detected`). An
execution can still stop. A task can wait for a context key that no earlier
task writes, trigger rules can wait for each other, or an external system
does not answer.

**Fix:** if task B reads a key that task A writes, declare
`dependencies = ["task_a"]` on B. Call `workflow.validate()`. Read the logs
with `RUST_LOG=cloacina::executor=debug,cloacina::execution_planner=debug`.

### An open run does not continue after a change of the crate name

**Symptom:** the log has `Failed to update task readiness for workflow execution ...: the loaded workflow ... is of the package or crate ..., not of ...`.
The waiting tasks have the wait reason `task_not_loaded`.

**Cause:** the task names of an open run contain the crate name that it started
with.

**Fix:** start the program with the earlier crate name on the same database
until the open runs end, or cancel them. See
[A change of the crate name](../../explanation/engine/workflow-versioning/#a-change-of-the-crate-name).

---

## Computation graphs

### The crate cloacina_computation_graph is not found

**Symptom:** `error[E0433]: failed to resolve: use of undeclared crate or module cloacina_computation_graph`.

**Cause:** the `#[computation_graph]` macro expands into code that uses the
`cloacina-computation-graph` crate.

**Fix:** in embedded use, depend on `cloacina` with the `macros` feature (on
by default); `cloacina` re-exports the crate. In a package, add
`cloacina-computation-graph` and `cloacina-macros` as dependencies.

### The graph does not fire

**Symptom:** the accumulators of a loaded graph get data, but the graph does
not run.

**Cause:** the reactor fires only when its criteria are met. `when_any`: one
or more sources have a new value since the last fire. `when_all`: each
declared source has a new value since the last fire.

**Fix:**

1. Check the `criteria` of the `#[reactor]` that the graph names with
   `trigger = reactor("...")`. With `when_all`, each source must send a first
   value.
2. Make sure that the source names of the graph are the accumulator names
   (case sensitive: `market_data` and `market-data` differ).
3. Read `RUST_LOG=cloacina::computation_graph::scheduler=debug`.

### A source is not in the cache

**Symptom:** `missing input: source 'my_source' not found in cache`.

**Cause:** the source has not sent a boundary yet, or its name in the graph
is not the accumulator name.

**Fix:** make sure that the names match exactly and that the accumulator
sends. A deserialization failure tells that the Rust type of the payload is
not the boundary type of the accumulator. Compare the type that the producer
serializes with the parameter type of the entry node.

### A task that invokes a graph fails

**Symptom:** `Graph '<name>' returned !success without an error message`, or
`FFI invoke_triggerless_graph for '<name>' failed: ...`.

**Cause:** the host adapter of a packaged trigger-less graph gives these
messages. The first: the graph failed in the plugin, and the panic details
are in the log of the plugin. The second: an infrastructure fault of the FFI
call.

**Fix:** for the first, read the log of the plugin. For the second, reload
the package. See
[Trigger-less Computation Graphs](../../explanation/engine/trigger-less-graphs/).

---

## Multi-tenancy

### "schema does not exist"

**Symptom:** `schema "tenant_acme" does not exist` or
`relation "tenant_acme.task_executions" does not exist`.

**Cause:** nobody has made the tenant schema yet. An administrator must make
the schema and run its migrations before the tenant can use it.

**Fix:** make the tenant with `DatabaseAdmin::create_tenant` (Rust) or
`cloaca.DatabaseAdmin(url).create_tenant(cloaca.TenantConfig("tenant_acme", "acme_user", None))`
(Python, PostgreSQL only). See [DatabaseAdmin](../database-admin/).

### "the schema does not exist, or this role cannot use it"

**Symptom:** a database call fails with
`search_path setup failed for tenant 'tenant_acme': the schema 'tenant_acme' does not exist, or this role cannot use it. No query runs: ...`.
A runner logs it for each poll, `cloacinactl admin cleanup-events --tenant`
ends with it, and a compiler shows `waiting_for_schema`.

**Cause:** the tenant schema of the process is not in the database.
Somebody removed the tenant while the process ran, or the name is wrong. Or
the database user has no `USAGE` right on the schema. PostgreSQL would find
each table in `public` then, so the pool gives no connection.

**Fix:** stop the process of a removed tenant. For a wrong name, start it
with the correct one. For a missing right, grant `USAGE` on the schema to
the database user, or use the user that `DatabaseAdmin::create_tenant` made.

### Data of one tenant shows in another tenant

**Symptom:** workflows of tenant A show for tenant B, or tasks run with the
wrong tenant.

**Cause:** each runner works on one schema. A runner on the wrong schema
breaks the isolation.

**Fix:** give each tenant its own runner (`DefaultRunner::with_schema`). Do
not share a `DefaultRunner` between tenants. Make sure that the
`default_tenant_id` of the reconciler configuration is the schema of the
runner.

### Permission errors of the admin API

**Symptom:** `SQL execution error: Failed to create schema 'tenant_new': permission denied for database cloacina`.

**Cause:** the admin role needs `CREATE` on the database, `CREATEROLE`, and
the right to give the grants of a tenant.

**Fix:**

1. Give the admin role these privileges, for example
   `CREATE ROLE cloacina_admin WITH LOGIN PASSWORD '...' CREATEROLE;` and
   `GRANT CREATE ON DATABASE cloacina TO cloacina_admin;`. Use it only to
   provision tenants, and the tenant credentials for the runner of a tenant.
2. Use valid names. A schema name starts with a letter or an underscore, and
   has only letters, digits and underscores. A username has the same rules,
   and cannot be a reserved PostgreSQL role name such as `postgres` or
   `pg_monitor`.

See the [DatabaseAdmin requirements](../database-admin/#requirements).

### A tenant create fails and the tenant does not exist

**Symptom:** a tenant create fails with
`this database has no tenant 'acme', but the database user 'acme' exists on the PostgreSQL server, and all databases of a server share its users`.
The code of the API error is `tenant_creation_failed`.

**Cause:** a PostgreSQL role belongs to the server, not to one database. The
end of the message tells the case:

- `No database uses it`: a database that somebody dropped left the user, or a person or a program outside Cloacina uses it. `DROP DATABASE`
  removes the schema of a tenant and leaves its user, its build role and its
  server role.
- `A database of the server uses it`: a tenant of a different database has
  this user.

**Fix:** for a user that a dropped database left, remove the tenant to drop
its roles, then create it again:

```bash
cloacinactl tenant delete acme
cloacinactl tenant create acme
```

The names of the build role and the server role hold the name of the database.
When the dropped database had a different name, these two roles stay. See
[Decommission a tenant](../../how-to/service/decommission-a-tenant/) for the
statement that finds them, and drop them.

In a program, call `DatabaseAdmin::remove_tenant("acme", "acme")`. For a user
that is in use, choose a different tenant name. PostgreSQL refuses to drop a
role that has rights in a database.

To see the databases that use a role, run:

```sql
SELECT DISTINCT d.datname
  FROM pg_shdepend s
  JOIN pg_roles r ON r.oid = s.refobjid AND s.refclassid = 'pg_authid'::regclass
  JOIN pg_database d ON d.oid = s.dbid
 WHERE r.rolname = 'acme';
```

---

## Packages

### "a bin target must be available for cargo run"

**Cause:** a package is a library. The compiler builds it as a `cdylib`, and
a runner loads it. You cannot run it directly.

**Fix:** pack and upload it (`cloacinactl package pack ./my-package`, then
`cloacinactl package upload ./my-package/my-package.cloacina`), or put the
archive in a watch directory of `cloacinactl daemon`. To check that it
compiles, run `cloacinactl package build ./my-package --release`. The package
needs `cloacina_workflow_plugin::package!()` at the crate root, and no
`[lib] crate-type` or `packaged` feature: see the
[package! macro reference](../package-shell-macro/).

### The reconciler does not load a package

**Symptom:** you uploaded a package, but its workflow is not in the runner.

**Cause:** the reconciler polls each `registry_reconcile_interval` (default
5 seconds), and it loads only a package with `build_status = 'success'`. A
new package starts as `pending`, and a compiler must build it.

**Fix:** make sure that a compiler runs (see
[Package uploads stay pending](#package-uploads-stay-pending)). Read
`RUST_LOG=cloacina::registry::reconciler=info`. Check the row:
`SELECT package_name, version, build_status, build_error FROM workflow_packages WHERE package_name = 'my_package';`.

### "Package already exists"

**Symptom:** `Package already exists: my_workflow v0.1.0. Set a new version
number in package.toml and pack the package again.`

**Cause:** each `(package_name, version)` pair is unique. The registry
refuses the same version again, so that it does not replace a running
package. A version whose build failed keeps its number: the registry refuses
a second upload of it, for the same files and for new ones. The version is
`[package].version` of `package.toml`, not the version in `Cargo.toml`.

**Fix:** increase the version in `package.toml`. In a Rust package, change
it in `Cargo.toml` too: the pack refuses two different versions. To replace a version,
unregister it first (`runner.get_workflow_registry()`, then
`unregister_workflow(name, version)` and `register_workflow(bytes)`). You
cannot unregister a package while it has active executions
(`Package is in use: my_workflow v0.1.0 has 3 active executions`): wait for
them, or cancel them.

### "was stored by a release before 0.16.0"

**Symptom:** `my_workflow v0.1.0 was stored by a release before 0.16.0, and
that version number cannot be used again.`

**Cause:** the upgrade to 0.16.0 does not carry the packages of 0.15.0 into
the package catalog. The server refuses their version numbers, also for the
same files.

**Fix:** increase the version in `package.toml`, pack the package and upload it.

### "is not a semantic version"

**Symptom:** `The version "1.0" of my_workflow is not a semantic version.`

**Cause:** the package catalog puts the versions of a package in order, so each
version must be a [semantic version](https://semver.org/). A text such as
`1.0`, `v1.0.0` or `2026-12` is not one.

**Fix:** set `version` in `package.toml` to a number of the form
`MAJOR.MINOR.PATCH`, for example `1.0.0`. `cloacinactl package validate` finds
such a version before the upload.

### "This server does not take a 'signature' field"

**Symptom:** `400 signature_field_removed` at the upload of a signed package.

**Cause:** a `cloacinactl` before 0.16.0 sends the signature next to the
archive. This server reads it from the archive.

**Fix:** install `cloacinactl` 0.16.0 or later. Pack the package again with
`cloacinactl package pack --sign`, and upload the archive.

---

## Python (Cloaca)

### ImportError or SIGSEGV when you import cloaca

**Symptom:** `Segmentation fault (core dumped)` at `import cloaca`, or
`ImportError: ... undefined symbol: _Py_Dealloc`.

**Cause:**

1. The wheel uses the stable ABI for Python 3.9 and later (`abi3-py39`).
   Python 3.8 or earlier does not work.
2. A wheel that you build from source with the `postgres` feature loads the
   libpq and the OpenSSL of the system. If the Python environment loads
   another OpenSSL, the symbols conflict. The published wheel has its own
   copy of the two libraries, and no other library uses it.
3. A `fork()` after the connection pool has started OpenSSL can cause a
   SIGSEGV ([diesel#3441](https://github.com/diesel-rs/diesel/issues/3441)).

**Fix:** use Python 3.9 or later. If you built the wheel, check the OpenSSL that
the module links (`ldd` on Linux, `otool -L` on macOS, on `cloaca.__file__`).
It must be the one that libpq expects. After `fork()`, use
`multiprocessing.set_start_method("spawn")`. If you build from source, do not
set `OPENSSL_STATIC=1`.

### The wheel does not support a database URL

**Symptom:** `Unknown database URL: the scheme is sqlite://; expected postgres:// or postgresql:// (this build has no sqlite backend)`. The message gives the scheme of the URL only. A URL of no backend, for example `mysql://`, gives the same error: correct the URL first.

**Cause:** the wheel was built without the `postgres` (libpq) or the `sqlite`
(bundled libsqlite3) feature. There is no `kafka` feature: event sources are
constructor provider crates.

**Fix:** the published wheel has the two backends (its maturin build turns on
`postgres`, `sqlite`, `macros` and `extension-module`); the package has no
pip extras. To build from source:
`maturin build --release --features "extension-module,postgres,sqlite,macros"`.
For PostgreSQL on Linux, install `libpq-dev`.

---

## Performance

### Tasks start slowly

**Symptom:** ready tasks wait some seconds before they start.

**Cause:** the scheduler polls for ready tasks at `scheduler_poll_interval`
(default 100 milliseconds, minimum 10). A larger interval or slow queries
add delay. Trigger polls have their own base interval,
`trigger_base_poll_interval` (default 1 second).

**Fix:** check the interval. Measure the query time with
`RUST_LOG=cloacina::execution_planner=trace`: above 50 milliseconds for each
poll, the database is the bottleneck. Make sure that the indexes of
`task_executions` exist (the migrations make them).

### High memory use from large contexts

**Symptom:** the memory of the runner grows while workflows run.

**Cause:** the runner copies the context for each task, so large values use
memory for each task that runs.

**Fix:** keep only a reference to large data in the context, and remove
values that later tasks do not need. The runner writes a warning for a
context over `context_warn_bytes` (default 1 MiB) and fails a context over
`context_max_bytes` (default 16 MiB). If memory is low, lower
`max_concurrent_tasks`.

### A cron schedule runs old fire times after downtime

**Symptom:** after a long downtime, one schedule runs again and again, each
run for an older fire time. `cloacina_schedule_lag_seconds` is high and goes
down slowly.

**Cause:** the schedule has `catchup_policy = "run_all"`. It runs each missed
fire time, oldest first, one run at a time. The default policy is `"skip"`.

**Fix:**

1. If the old fire times have no value, declare the schedule with `skip`
   (the trigger attribute `catchup`, or `catchup_policy` on an instance). To
   drop a backlog that exists, set `last_run_at` of the schedule row to now.
2. If they must run, let the backlog drain. Each run gets the interval of its
   fire time in `interval_start` and `interval_end`.
3. `cron_max_catchup_executions` does not make the backlog shorter. It is the
   number of missed fire times that the scheduler reads in one pass.

---

## Service

### Package uploads stay pending

**Symptom:** an upload succeeds, but the workflow does not become available,
and the package row stays at `build_status = 'pending'`.

**Cause:** a compiler (`cloacina-compiler`) must build a new package: it
compiles a Rust package and vendors the dependencies of a Python package. It
polls the database for `pending` rows. A compiler builds the packages of one
tenant: the tenant of `--tenant-schema`, or `public` without the flag. With
no compiler for the tenant of the package, the row does not change. The logs
of the server and of the other compilers say nothing. An upload with the
content of a package that the compiler built before starts as `success`.

After one minute, `cloacinactl package inspect <package_id>` shows a
`Pending` line (`pending_reason` in the JSON output) that names the tenant.
The workflow page of the web UI shows the same text in a "Pending" notice.
The Workflows list of the web UI shows the package with the mark `pending`.

**Fix:** run a compiler for the tenant of the package on the same database
(`cloacinactl compiler start --database-url "$DATABASE_URL" --tenant-schema <tenant>`).
Each tenant needs its own compiler, `public` too: see
[How many compilers a deployment runs](../../how-to/service/running-the-compiler/#how-many-compilers-a-deployment-runs).
In the Helm chart, `compiler.enabled` is `false` by default: set it to `true`.
`cloacinactl compiler status` (it reads `--addr`, else
`[compiler].local_addr`) shows the health and the queue of one compiler: the
packages of the tenant on its `tenant` line. `GET /v1/compiler/status` (admin)
counts the packages of all tenants, and its `tenants` list names each tenant
that has a package that waits or builds. The Health page of the web UI shows
that list to a platform admin, under "Builds by tenant".

On a server that starts the builds itself (`CLOACINA_TENANT_COMPILERS=true`,
`fleet.compiler.enabled` in the Helm chart), no compiler runs all the time.
There the `Pending` line tells what the server knows of the build:

| The line says | What to do |
|---|---|
| `the most at one time` | Wait: the build starts after a different one ends. A tenant has 4 builds at one time. `CLOACINA_TENANT_COMPILER_MAX_BUILDS` sets the limit for all tenants |
| `the build did not start` | Read the log line `builds: start failed` of the server. It has the error of Kubernetes or Docker |
| `the build has not reported` | The build started, and its compiler does not run yet. Look at the pod `cloacina-build-<package_id>-…` in the namespace of the tenant: it can wait for a node or for its image. The fetch of the dependencies does not report, so a long fetch gives this line too |
| `the server has not started the build` | Read the log lines `builds:` and `build waits:` of the server |

With more than one server replica, one replica starts the builds. A different
replica does not know a limit or a failed start. It gives the last line of the
table, or no line while the row is `building`.

A compiler whose `--tenant-schema` names a tenant that does not exist builds
nothing: its log says `waiting for the tenant schema`, and
`cloacinactl compiler status` shows `status: waiting_for_schema`. Create the
tenant, or start the compiler with the correct name.

### A Rust build fails: the Rust toolchain of the compiler is too old

**Symptom:** each Rust package fails to build, and Python packages build.
The build error of `cloacinactl package inspect <package_id>` starts with
`the Rust toolchain of the compiler is too old`. The log of the compiler has
a warning with the same cause from its start.

**Cause:** the compiler runs the `cargo` and the `rustc` of its `PATH`, and
that `rustc` is older than the Cloacina crates need. This occurs with a
compiler that runs as a local process (`cloacinactl compiler start`). The
release image has its own toolchain.

**Fix:** start the compiler with a newer toolchain: see
[The Rust toolchain of the builds](../../how-to/service/running-the-compiler/#the-rust-toolchain-of-the-builds).
Then raise the version of the package and upload it again.

### The fleet executor runs nothing

**Symptom:** with the fleet executor (the default), executions start but no
task runs, with no error.

**Cause:** the fleet executor dispatches only to live agents of the tenant of
the work. `public` is a tenant too: its work needs agents with an API key of
`public`.

**Fix:** as an admin, read `GET /v1/agents` for a live agent of the tenant.
Start one with an API key of that tenant
(`CLOACINA_API_KEY=<tenant-api-key> cloacina-agent --server http://localhost:8080`;
the agent refuses `--api-key`).
If each tenant has the same trust as the server, start the server with
`--single-trust`; the tasks then run in the server process. See
[Tenant code and the server process](../../explanation/service/security-model/#tenant-code-and-the-server-process).

### The server does not start: --default-executor 'default' needs --single-trust

**Cause:** the in-process executor runs tenant tasks in the server process.
Without single trust, the server runs no tenant code.

**Fix:** do not set `--default-executor`, or set it to `fleet`, and run
agents for each tenant. If each tenant has the same trust as the server, add
`--single-trust` (`CLOACINA_SINGLE_TRUST=true`, chart value
`server.singleTrust=true`).

### A workflow is not loaded: not_loaded_reason, or "is refused"

**Cause:** the version has a good build, and its load failed or waits. The state is
`not loaded` in `cloacinactl package versions <NAME>`, with the reason under the
row, and the workflow page has the alert "Not loaded".

- `load_status` `failed` on the workflow detail: `not_loaded_reason` and
  `load_error` have the error of the last load. One example is a trigger with
  the name of a trigger of another package. Other examples are a condition of a
  reactor subscription that does not parse, and an import that raises.

Without single trust, the server loads a package from the metadata document that
its compiler stored.

- `not_loaded_reason` with no `load_error` on the workflow detail: the compiler did not write the
  document yet, or could not write it. It describes the package on its next
  pass.
- `build_status` `failed` with "is refused" in `build_error`: an accumulator
  of the package has a type that is not `passthrough`, `stream`, `state`,
  `batch` or `polling`. The reason names the accumulator.
- A server of an earlier release refused a package for its reactor code. It refused a
  stream accumulator on a native provider, a native reactor member, a Python
  stream accumulator, or a polling accumulator in a Rust package. This
  release refuses none of them: the reactor of a package runs on an agent of
  the tenant.

**Fix:**

1. For a `load_error`, correct the cause. A fault in the package needs a new
   version. A cause outside the package needs no step: the server tries again
   after at most 5 minutes. An example is a publisher package that was not there. To try at once, run
   `cloacinactl package activate <NAME> <VERSION>`.
2. For a version that waits for its document, make sure that the compiler of the
   tenant runs, with the version of the server.
3. For a refusal, correct the accumulator type that the reason names. Then
   publish a new version of the package.
4. For a package that an earlier release refused, publish a new version.

### A poll trigger does not fire: last_poll_error

**Cause:** on a server without single trust, each poll runs on an agent of
the tenant of the trigger. `last_poll_error` in
`GET /v1/tenants/{tenant_id}/triggers` tells why the last poll gave no
answer. Such a poll fires nothing. The reasons:

- The tenant has no live agent.
- Its agents are of a release before poll packets (they do not register
  `job:poll`).
- No agent runs on a platform that the package has a build for.
- Each agent is full.
- No answer came within the time limit of the poll plus 10 seconds. The limit
  is the `poll_timeout` of the trigger, or `--fleet-poll-timeout-s`.
- The agent refused the poll, or the trigger returned an error.

**Fix:** run an agent of the tenant, of this release, on a platform that has a
build of the package. With an actuator, the fleet loop keeps one agent for a
tenant with a poll trigger, and one more while the platform is wrong. The agent
limit of the tenant must permit that agent. With agents that register
themselves, keep one running.

If a poll runs past its limit, make it faster or set `poll_timeout` on the trigger. To change the limit of all
triggers, increase `--fleet-poll-timeout-s`.
`cloacina_fleet_polls_missed_total{reason}` counts the missed polls.

### A Python polling accumulator sends nothing

**Cause:** on a server without single trust, the poll function runs in the
worker of its reactor, on an agent of the tenant. With no live agent of the tenant on the
right platform the reactor has no owner (`unassigned` in `GET /v1/health/reactors`)
and nothing polls. A poll function that returns `None` sends nothing, and the
worker logs and drops a value that is not JSON.

**Fix:** run an agent of the tenant, of this release. With an actuator, the
fleet loop keeps one agent for a tenant with a reactor.

### A Rust polling accumulator in a package sends nothing

**Cause:** the host calls the poll function through the plugin interface of
the package. The log of the process that runs the reactor (on a server
without single trust, the log of the agent) gives the reason:

- "the poll gave no value": the poll function panicked, or the poll passed
  its time limit. The next interval polls again.
- "the poll before has not returned": a poll blocks its thread. The host
  polls nothing for that accumulator until the poll returns.

A poll function that returns `None` sends nothing and writes no warning.

**Fix:** for a slow poll, make the function faster, or set a longer limit
with `timeout` on `#[polling_accumulator]`. Do not block the thread in the
poll function: use async calls.

### A reactor does not load: a polling accumulator has no poll function

**Cause:** the host finds the poll function of each polling accumulator when
it loads the reactor. The error "polling accumulator '...' has no poll
function" names the package, the reactor and the accumulator, and gives one
of these reasons:

- "the package library has no method `invoke_accumulator_poll`": the Rust
  package is from a build before this release.
- "the package does not declare '...' with `#[polling_accumulator]`": a
  `[[metadata.accumulators]]` entry of a Rust package sets `type = "polling"`
  for an accumulator that has no poll function.
- "no Python function with `@cloaca.polling_accumulator` has this name": the
  same, for a Python package.

On a server without single trust, the reactor shows as `failed` with the
error ([A reactor cannot run on its agent](#a-reactor-cannot-run-on-its-agent)). A daemon and a server with `--single-trust` refuse the
package, and their log has the error. On a server, the `build_error` of the
package also has it.

**Fix:** build the Rust package again with this release. For an entry of
`[[metadata.accumulators]]`, correct the type, or write the poll function
with the name of the accumulator. Then publish a new version of the package.

### A reactor is unassigned

**Symptom:** `GET /v1/health/reactors` shows the reactor with the health
`{"state": "unassigned"}`. Injected events and manual fires have no effect.

**Cause:** on a server without single trust, a reactor runs on an agent of
its tenant, and no agent can take the reactor now. The `health` has the field
`wait_reason`, with a `code` and a `message`. The log of the server has the
message too. The events and the fires wait in the outbox.

| `code` | Cause |
|---|---|
| `no_agent` | The tenant has no live agent in the pool `default`. Or no agent there registers `job:reactor`: it is of an earlier release, or it is not on Unix |
| `platform` | No agent runs on a platform that each package of the reactor has a build for |
| `plugin_interface` | No agent loads the plugin interface of the packages |
| `no_capacity` | Each agent is full. A reactor holds one slot for as long as it runs |
| `too_large` | The reactor requests more memory than an agent has |
| `dispatch_retry` | The server could not read the builds, or a package has no active build |

**Fix:** run an agent of the tenant, of this release, in the pool `default`,
with a free slot. For `platform`, run an agent of a platform that the message
names, or build the package for the platform of the agents. The server gives
the reactor to the agent, and the events and the fires that waited run. With an
actuator, the fleet loop keeps one agent for a tenant with a reactor. For
`platform`, it keeps one agent more, when the agent limit of the tenant permits
it. It cannot select the platform of an agent.

A reactor with an owner can also have a `wait_reason`. The owner then runs the
old version, and no agent can run the new one.

### A reactor cannot run on its agent

**Symptom:** `cloacinactl reactor list` and `GET /v1/health/reactors` show the
reactor with the health `{"state": "failed", "error": ..., "failures": ...,
"next_try_at": ...}`. The reactor does not fire.

**Cause:** the reactor has an owner agent, and the agent cannot run it. `error`
has the reason: the package did not load, the agent could not fetch the
package, or the worker of the reactor ended. An agent of 0.15.0 or earlier
does not report this. The reactor then stays `starting`, and the log of the
agent has the reason, on the line "the reactor's worker ended".

The agent tries again. The wait after a failed load is 1 second, doubles with
each failure, and is 5 minutes at most.

**Fix:** correct the package and publish a new version. The server sends the
new version to the agent, which starts it at once. Injected events wait in the
outbox until the reactor runs.

### A reactor is stale

**Symptom:** `GET /v1/health/reactors` shows the reactor with the health
`{"state": "stale", "reported_at": ..., "last": ...}`. Its fires do not rise.

**Cause:** the reactor has an owner agent, and the server has stored no
report of it for more than 90 seconds. A worker sends its report at least
every 30 seconds. The agent lives, because the server takes a reactor from a
dead agent and shows it as `unassigned`. So the worker of the reactor hangs,
or the agent's delivery WebSocket does not carry
its frames.

**Fix:** read the log of the agent in `owner_agent_id` for the reactor's
name. The agent logs the cause when a worker ends, and starts the worker
again from the last checkpoint. If the worker hangs, stop that agent: the server gives the
reactor to another agent with a new epoch.

### A reactor is degraded: checkpoint_over_max

**Symptom:** the health of the reactor is `degraded` and has
`checkpoint_over_max`, with `bytes`, `max_bytes` and `largest_accumulators`.
`cloacina_reactor_checkpoints_over_max_total` rises. Injected events stay
open in the outbox.

**Cause:** the state of the reactor and its accumulators is over
`--reactor-checkpoint-max-bytes` (256 KiB by default). The agent does not
send such a checkpoint. The reactor keeps running, but nothing after its
last stored checkpoint is durable, and the agent does not ack its injected events.
On a server with `--single-trust`, the size is that of the reactor's rows in
the database, and the server does not write them.

**Fix:** make the state smaller. `largest_accumulators` names the
accumulators to look at. Lower the `capacity` of a state accumulator or the
`max_buffer_size` of a batch accumulator. Or pass large data as a pointer (a
key or a URL). Or raise `--reactor-checkpoint-max-bytes` on the server; the
reactor gets the new limit at its next start. The reactor goes back to its
state when a checkpoint fits, and the agent acks the events then.

### An injected event is refused: accumulator_event_too_large

**Symptom:** `POST /v1/health/accumulators/{name}/inject` answers `413` with
the code `accumulator_event_too_large`.

**Cause:** the event is over `--reactor-value-max-bytes` (8 KiB by default),
the limit of one value of a reactor. The accumulator drops an event
over the limit that comes from the accumulator WebSocket or from a stream
source. It counts the event in
`cloacina_accumulator_values_over_limit_total{at="socket"}` or
`{at="source"}`.

**Fix:** send a pointer to the data (a key or a URL) and let a node read it.
Or raise `--reactor-value-max-bytes` on the server.

### A stream accumulator does not start: a variable has no value

**Symptom:** a stream accumulator with a `{{ VAR }}` in its config, for
example `broker = "{{ KAFKA_BROKER }}"`, does not start. The server's
environment has the variable.

**Cause:** on a server without single trust, the accumulator runs in the
worker of its reactor, on an agent. The worker resolves the variable from
the agent's environment.

**Fix:** set `CLOACINA_VAR_<NAME>` in the environment of the tenant's
agents, and make sure that the agents can reach the broker.

### Pagination: total is the page size

**Symptom:** a script pages through a list endpoint and uses `total` to stop.
It stops after the first page, or it does not stop.

**Cause:** in the list envelope `{"items": [...], "total": N}`, `total` is
the number of items on the returned page, not the number of rows.

**Fix:** page with `limit` and `offset`. Stop when a page has fewer items
than `limit`.

### cloacinactl refuses config.toml

**Symptom:** each `cloacinactl` command stops with an error such as
`Error: config file ~/.cloacina/config.toml: TOML parse error at line 4, column 1`,
then `unknown field ...` with the valid keys.

**Cause:** the configuration schema refuses unknown fields. One unknown or
misspelled key, a value of the wrong type, or bad TOML makes the file fail to
parse. The command then stops. It does not use the defaults.

**Fix:** open the file at the line that the error names, and correct or
remove the key. The error lists the valid keys of the section; the
[CLI Reference](../cli/) gives each key. `cloacinactl config set` and
`cloacinactl config profile set` write only known keys.

---

## More help

For another error, turn on verbose logs
(`RUST_LOG=cloacina=debug,cloacina::executor=trace`). Read the error types in
`crates/cloacina-storage/src/error.rs`, and search the issues of the repository. Problems of the development environment (pre-commit hooks,
examples after an API change, a port in use) are in
[Repository Structure](../../contributing/repository-structure/#development-problems).
