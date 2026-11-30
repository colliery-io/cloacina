---
title: "Troubleshooting"
description: "Solutions to common problems when using Cloacina"
sidebar:
  order: 56
---

This page lists common problems of Cloacina, in groups. Each entry gives the
symptom, the cause and the solution.

---

## Database

### 1. Migrations or schema errors at startup

**Symptom:**

```
Database connection failed: connection refused
```

The runner does not start, or it reports a missing table.

**Cause:**

- The PostgreSQL service is not running, or the SQLite file path is wrong.
- The database URL points to the wrong database.
- The runner was made with `DefaultRunner::with_database(...)`. This
  constructor does not run migrations: the caller must migrate first.

**Solution:**

1. Make sure that the database service runs:
   ```bash
   # PostgreSQL
   pg_isready -h localhost -p 5432

   # SQLite: the file path must exist and be writable
   ls -la /path/to/your/database.sqlite
   ```
2. Make the runner with `DefaultRunner::new` or `DefaultRunner::builder()`.
   These run the migrations at startup.
3. If you use `DefaultRunner::with_database(...)`, migrate the schema first.
   For a tenant schema, `DatabaseAdmin::create_tenant` runs the migrations.

---

### 2. "database is locked" with SQLite

**Symptom:**

```
database is locked
```

Operations on the SQLite backend fail from time to time.

**Cause:**

SQLite allows only one writer at a time. Cloacina sets `journal_mode=WAL` and
`busy_timeout=30000` on each SQLite connection, so a writer waits up to 30
seconds for the lock. If two processes write to one SQLite file, the wait can
still end with this error.

**Solution:**

1. Give each test process its own database file. Do not share a SQLite file
   between processes at the same time.
2. Run one runner on one SQLite file.
3. If you need more than one runner, use PostgreSQL:
   ```rust
   let db = Database::new("postgresql://user:pass@db.example.com/cloacina", "cloacina", 10);
   ```

---

### 3. All connections of the pool are in use

**Symptom:**

Requests or task executions hang, or they fail with an error that starts with
`Connection pool error:`.

**Cause:**

All connections of the pool are in use. These are the usual causes:

- `db_pool_size` is too small for the concurrency.
- Long transactions hold connections.
- Application code keeps connections and does not release them.

**Solution:**

1. Increase the pool size of the runner. The default is 10. On SQLite, the
   pool size is always 4.
   ```rust
   let config = DefaultRunnerConfig::builder()
       .db_pool_size(20)
       .build()?;
   ```
2. Make the pool larger than `max_concurrent_tasks`. The scheduler, the
   stale claim sweeper and the reconciler also use connections.
3. Do not hold a database connection across an `await` in task code.
4. To see the pool activity, set `RUST_LOG=deadpool=debug`.

---

### 4. Tasks stay in "Running" after a runner stops

**Symptom:**

Tasks stay in the `Running` state for a long time. The logs can show:

```
mark_failed FAILED after retries — task row stays Running until the stale-claim sweeper recovers it; workflow completion is delayed
```

**Cause:**

A runner stopped (for example, a crash or `SIGKILL`) while it held task
claims. Its heartbeat stopped, but the claim stays on the task row. The task
waits until the stale claim sweeper releases the claim.

**Solution:**

1. Wait for the stale claim sweeper. It runs each
   `stale_claim_sweep_interval` (default 30 seconds). It releases a claim
   whose heartbeat is older than `stale_claim_threshold` (default 60
   seconds), and sets the task back to `Ready`. After its start, the sweeper
   waits one `stale_claim_threshold` before it releases claims.
2. To find stale claims faster, set lower values. `stale_claim_threshold`
   must be greater than `heartbeat_interval` (default 10 seconds), or
   `build()` returns an error.
   ```rust
   let config = DefaultRunnerConfig::builder()
       .stale_claim_sweep_interval(Duration::from_secs(15))
       .stale_claim_threshold(Duration::from_secs(30))
       .build()?;
   ```
3. Use a new database for each test run of packaged workflows. Old state
   from an earlier run gives wrong failures.

---

## Runtime errors

### 5. "Workflow not found" after registration

**Symptom:**

```
Workflow not found: my_workflow
```

or

```
Workflow not found in registry: my_workflow
```

**Cause:**

- You registered the workflow in another runner instance.
- The package is in the database, but the reconciler has not loaded it yet.
- The name at execution is not the registered name.

**Solution:**

1. Wait for the reconciler. It runs each `registry_reconcile_interval`
   (default 5 seconds).
   ```rust
   let config = DefaultRunnerConfig::builder()
       .registry_reconcile_interval(Duration::from_secs(10))
       .build()?;
   ```
2. Use the exact registered workflow name:
   ```rust
   runner.execute("my_workflow", context).await?;
   ```
3. Keep startup reconciliation on (the default). The runner then loads the
   packages before it takes work.
   ```rust
   let config = DefaultRunnerConfig::builder()
       .registry_enable_startup_reconciliation(true)
       .build()?;
   ```
4. Read the reconciler logs:
   ```bash
   RUST_LOG=cloacina::registry::reconciler=debug cargo run
   ```

---

### 6. A task panics

**Symptom:**

A task panics:

```
thread 'tokio-runtime-worker' panicked at 'index out of bounds: ...'
```

**Cause:**

The executor does not catch a panic in a task with `catch_unwind`. A panic
does not give a `TaskError`, so the retry policy does not apply to it.

**Solution:**

1. Return a `TaskError` from the task. Do not panic.
2. If the task calls synchronous code that can panic, catch the panic in the
   task:
   ```rust
   use std::panic::AssertUnwindSafe;

   #[task]
   pub async fn risky_step(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
       let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
           // synchronous code that can panic
       }));
       result.map_err(|_| TaskError::ExecutionFailed {
           message: "Task panicked".to_string(),
           task_id: "risky_step".to_string(),
           timestamp: chrono::Utc::now(),
       })
   }
   ```
3. In Python tasks, raise a Python exception for an error.

---

### 7. Context serialization errors

**Symptom:**

```
Serialization error: invalid type: ...
```

or

```
Context error in task my_task: ...
```

**Cause:**

The context holds `serde_json::Value` values. A value that JSON cannot
represent fails:

- Byte arrays: encode them as base64.
- Function pointers or closures.
- Types without `Serialize` and `Deserialize`.
- `NaN` and infinite floating point values.

**Solution:**

1. Derive the Serde traits on each type that you put in the context, and use
   `insert_as`:
   ```rust
   #[derive(Serialize, Deserialize)]
   struct MyData {
       name: String,
       count: u64,
   }

   context.insert_as("my_data", MyData { name: "a".into(), count: 1 })?;
   ```
2. Encode binary data as base64:
   ```rust
   use base64::Engine;
   let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
   context.insert("binary_data", serde_json::json!(encoded))?;
   ```
3. For a complex type, keep only the data that the later tasks need.
4. Check floating point values for `NaN` and infinity before you insert them.

---

### 8. Task timeout or workflow timeout

**Symptom:**

```
Task timeout: my_task exceeded 300s
```

or

```
Workflow timeout after 3600s
```

**Cause:**

The default limits are:

- **Task timeout** (`task_timeout`): 300 seconds. A task with its own time
  limit uses that limit.
- **Workflow timeout** (`workflow_timeout`): 3600 seconds. It applies only to
  the wait of the blocking `execute()` call, not to `execute_async`.

A long task (a large data transfer, an external call with retries) can go
past these limits.

**Solution:**

1. Increase the task timeout:
   ```rust
   let config = DefaultRunnerConfig::builder()
       .task_timeout(Duration::from_secs(1800))
       .build()?;
   ```
2. Increase the workflow timeout:
   ```rust
   let config = DefaultRunnerConfig::builder()
       .workflow_timeout(Some(Duration::from_secs(7200)))
       .build()?;
   ```
3. To remove the workflow timeout, set it to `None`:
   ```rust
   let config = DefaultRunnerConfig::builder()
       .workflow_timeout(None)
       .build()?;
   ```
4. Divide a long task into smaller tasks.

---

### 9. A workflow does not progress

**Symptom:**

An execution runs, but no task moves. The tasks stay `Pending`. The scheduler
log shows no task that becomes ready.

**Cause:**

Cloacina finds explicit dependency cycles at compile time and at validation
(`ValidationError::CyclicDependency`). An execution can still stop when:

- A task waits for a context key that no earlier task writes.
- The trigger rules of tasks wait for each other.
- An external system that a task needs is blocked.

**Solution:**

1. If task B reads a context key that task A writes, declare the dependency:
   ```rust
   #[task(dependencies = ["task_a"])]
   pub async fn task_b(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
       Ok(())
   }
   ```
2. Validate the workflow:
   ```rust
   if let Err(ValidationError::CyclicDependency { cycle }) = workflow.validate() {
       eprintln!("Cycle detected: {:?}", cycle);
   }
   ```
3. Read the debug logs, to see which tasks wait:
   ```bash
   RUST_LOG=cloacina::executor=debug,cloacina::execution_planner=debug cargo run
   ```

---

## Computation graphs

### 10. The crate cloacina_computation_graph is not found

**Symptom:**

```
error[E0433]: failed to resolve: use of undeclared crate or module `cloacina_computation_graph`
```

**Cause:**

The `#[computation_graph]` macro expands into code that uses types of the
`cloacina-computation-graph` crate. If the crate is not a dependency, the
build fails.

**Solution:**

1. In embedded use, depend on `cloacina` with the `macros` feature (on by
   default). `cloacina` re-exports the crate.
   ```toml
   [dependencies]
   cloacina = { version = "0.12", features = ["macros"] }
   ```
2. In a package, add the dependency:
   ```toml
   [dependencies]
   cloacina-computation-graph = "0.12"
   cloacina-macros = "0.12"
   ```

---

### 11. The graph does not fire

**Symptom:**

The graph is loaded and the accumulators get data, but the graph function
does not run.

**Cause:**

The reactor fires the graph only when its criteria are met:

- **`when_any`**: one or more sources have a new value since the last fire.
- **`when_all`**: each declared source has a new value since the last fire.

With `when_all`, if one source does not send, the graph does not fire.

**Solution:**

1. Check the criteria on the reactor. The graph names its reactor:
   ```rust
   #[cloacina_macros::reactor(
       name = "my_reactor",
       accumulators = [source1, source2],
       criteria = when_any(source1, source2),
   )]
   pub struct MyReactor;

   #[cloacina_macros::computation_graph(
       trigger = reactor("my_reactor"),
       graph = { ... }
   )]
   ```
2. Make sure that each source sends. Read the scheduler debug logs:
   ```bash
   RUST_LOG=cloacina::computation_graph::scheduler=debug cargo run
   ```
3. Make sure that the source names of the graph are the accumulator names.
   `market_data` and `market-data` are two different names.
4. With `when_all`, make sure that each source sends a first value.

---

### 12. A source is not in the cache

**Symptom:**

```
missing input: source 'my_source' not found in cache
```

**Cause:**

The graph reads a source that has no value in the InputCache of the reactor:

- The source has not sent a boundary yet.
- The source name in the graph is not the accumulator name.

**Solution:**

1. Make sure that the source names match exactly. Source names are case
   sensitive.
2. Make sure that the accumulator sends a value.
3. Check the payload type. The wire format is bincode in each build profile.
   If deserialization fails, the Rust type of the payload is not the boundary
   type of the accumulator. Compare the type that the producer serializes
   with the parameter type of the entry node.

---

## Multi-tenancy

### 13. "schema does not exist"

**Symptom:**

```
schema "tenant_acme" does not exist
```

or

```
relation "tenant_acme.task_executions" does not exist
```

**Cause:**

Nobody has made the tenant schema yet. Each tenant has its own PostgreSQL
schema. An administrator must make the schema and run its migrations before
the tenant can use it.

**Solution:**

1. Make the tenant with the `DatabaseAdmin` API:
   ```rust
   use cloacina::database::admin::{DatabaseAdmin, TenantConfig};

   let admin = DatabaseAdmin::new(database);
   let credentials = admin.create_tenant(TenantConfig {
       schema_name: "tenant_acme".to_string(),
       username: "acme_user".to_string(),
       password: String::new(), // empty: the call makes a password
   }).await?;
   ```
2. In Python (PostgreSQL URLs only):
   ```python
   import cloaca

   admin = cloaca.DatabaseAdmin(database_url)
   config = cloaca.TenantConfig("tenant_acme", "acme_user", None)  # None: the call makes a password
   creds = admin.create_tenant(config)
   ```
3. Make sure that the schema exists:
   ```sql
   SELECT schema_name FROM information_schema.schemata
   WHERE schema_name = 'tenant_acme';
   ```

---

### 14. Data of one tenant shows in another tenant

**Symptom:**

Workflows of tenant A show for tenant B, or tasks run with the wrong tenant.

**Cause:**

Each runner instance works on one schema. If a runner uses the wrong schema,
the isolation breaks.

**Solution:**

1. Give each tenant its own runner, on its own schema:
   ```rust
   let runner = DefaultRunner::with_schema(
       "postgresql://acme_user:pass@db.example.com/cloacina",
       "tenant_acme",
   ).await?;
   ```
2. Do not share a `DefaultRunner` between tenants. The database pool of the
   runner is for one schema.
3. Make sure that the `default_tenant_id` of the reconciler configuration is
   the schema of the runner.

---

### 15. Permission errors of the admin API

**Symptom:**

```
SQL execution error: Failed to create schema 'tenant_new': permission denied for database cloacina
```

**Cause:**

The `DatabaseAdmin` operations need more PostgreSQL privileges. The admin
role must have:

- `CREATE` on the database, to make schemas.
- `CREATEROLE`, to make the tenant users and roles.
- The right to give the grants of a tenant.

**Solution:**

1. Make an admin role:
   ```sql
   CREATE ROLE cloacina_admin WITH LOGIN PASSWORD 'secure_pass' CREATEROLE;
   GRANT CREATE ON DATABASE cloacina TO cloacina_admin;
   GRANT ALL ON SCHEMA public TO cloacina_admin;
   ```
2. Use the admin role only to provision tenants. Use the tenant credentials
   for the runner of a tenant:
   ```rust
   let admin_db = Database::new("postgresql://cloacina_admin:pass@db.example.com/cloacina", "cloacina", 10);
   let admin = DatabaseAdmin::new(admin_db);

   let tenant_db = Database::new(&credentials.connection_string, "cloacina", 10);
   ```
3. Use valid names. Cloacina checks the names to prevent SQL injection:
   - A schema name starts with a letter or an underscore, and has only
     letters, digits and underscores.
   - A username has the same rules. It also cannot be a reserved PostgreSQL
     role name, for example `postgres` or `pg_monitor`.

For the full list of privileges, see the
[DatabaseAdmin API Reference](../database-admin/#requirements).

---

## Packages

### 16. "a bin target must be available for cargo run"

**Symptom:**

```
error: a bin target must be available for `cargo run`
```

You try `cargo run` on a workflow package.

**Cause:**

A package is a library. The compiler builds it as a `cdylib`, and a runner
loads it. You cannot run a package directly.

**Solution:**

1. Pack the source into a `.cloacina` archive, and upload it to a server:
   ```bash
   cloacinactl package pack ./my-package
   cloacinactl package upload ./my-package/my-package.cloacina
   ```
   With `cloacinactl daemon`, put the archive in a watch directory.
2. You do not need to add `[lib] crate-type` or a `packaged` feature. If the
   `Cargo.toml` does not have them, the compiler adds them. Put
   `cloacina_workflow_plugin::package!()` at the crate root. See the
   [package! macro reference](../package-shell-macro/).
3. To check that the package compiles on your computer:
   ```bash
   cloacinactl package build ./my-package --release
   ```

---

### 17. The reconciler does not load a package

**Symptom:**

You uploaded a package, but its workflow is not in the runner.

**Cause:**

The reconciler polls for new packages each `registry_reconcile_interval`
(default 5 seconds). It loads only a package with `build_status = 'success'`.
A new package starts as `pending`, and a compiler must build it first.

**Solution:**

1. Make sure that a compiler runs. See
   [Package uploads stay pending](#28-package-uploads-stay-pending).
2. Set the reconcile interval if necessary:
   ```rust
   let config = DefaultRunnerConfig::builder()
       .registry_reconcile_interval(Duration::from_secs(5))
       .build()?;
   ```
3. Read the reconciler logs:
   ```bash
   RUST_LOG=cloacina::registry::reconciler=info cargo run
   ```
4. Check the package in the database:
   ```sql
   SELECT package_name, version, build_status, build_error FROM workflow_packages
   WHERE package_name = 'my_package';
   ```

---

### 18. "Package already exists"

**Symptom:**

```
Package already exists: my_workflow v0.1.0
```

**Cause:**

Each `(package_name, version)` pair is unique. The registry refuses the same
version again, so that it does not replace a running package.

**Solution:**

1. Increase the version in the package manifest:
   ```toml
   [package]
   name = "my_workflow"
   version = "0.1.1"
   ```
2. To replace a version, unregister it first. Get the registry from the
   runner:
   ```rust
   let registry = runner.get_workflow_registry().await
       .expect("registry reconciler enabled");
   registry.unregister_workflow("my_workflow", "0.1.0").await?;
   registry.register_workflow(std::fs::read("updated.cloacina")?).await?;
   ```
3. You cannot unregister a package while it has active executions:
   ```
   Package is in use: my_workflow v0.1.0 has 3 active executions
   ```
   Wait for the executions to end, or cancel them.

---

## Python (Cloaca)

### 19. ImportError or SIGSEGV when you import cloaca

**Symptom:**

```python
>>> import cloaca
Segmentation fault (core dumped)
```

or

```
ImportError: /path/to/cloaca.so: undefined symbol: _Py_Dealloc
```

**Cause:**

1. **Python version:** the wheel uses the stable ABI for Python 3.9 and later
   (`abi3-py39`). Python 3.8 or earlier does not work.
2. **OpenSSL and libpq:** with the `postgres` feature, the library links to
   the system OpenSSL. If the Python environment loads another OpenSSL, the
   symbols conflict.
3. **`fork()`:** a `fork()` after the connection pool has started OpenSSL can
   cause a SIGSEGV. See [diesel#3441](https://github.com/diesel-rs/diesel/issues/3441).

**Solution:**

1. Check the Python version:
   ```bash
   python --version  # 3.9 or later
   ```
2. Check the OpenSSL that the module links:
   ```bash
   # Linux
   ldd $(python -c "import cloaca; print(cloaca.__file__)")

   # macOS
   otool -L $(python -c "import cloaca; print(cloaca.__file__)")
   ```
   The OpenSSL version must be the one that libpq expects.
3. For a SIGSEGV after `fork()`, use the `spawn` start method:
   ```python
   import multiprocessing
   multiprocessing.set_start_method("spawn")
   ```
4. If you build from source, use the system OpenSSL. Do not set
   `OPENSSL_STATIC=1`.

---

### 20. The wheel does not support a database URL

**Symptom:**

```
Unknown database URL: the scheme is sqlite://; expected postgres:// or postgresql:// (this build has no sqlite backend)
```

The message gives the scheme of the URL only. A URL of no backend, for example `mysql://`, gives the same error. Correct the URL first.

**Cause:**

The wheel was built without one of the backend features:

- `postgres`: PostgreSQL support (needs libpq).
- `sqlite`: SQLite support (bundled libsqlite3).

There is no `kafka` feature: event sources are constructor provider crates.

**Solution:**

1. The published wheel has the two backends. Its maturin build turns on
   `postgres`, `sqlite`, `macros` and `extension-module`. The package has no
   pip extras.
2. To build from source with the two backends:
   ```bash
   pip install maturin
   maturin build --release --features "extension-module,postgres,sqlite,macros"

   # Or in development mode
   maturin develop --features "extension-module,postgres,sqlite,macros"
   ```
3. For PostgreSQL on Linux, install `libpq-dev`:
   ```bash
   sudo apt-get install libpq-dev
   ```

---

### 21. Context type errors between Python and Rust

**Symptom:**

Setting a context value raises an error, or a task fails with:

```
Context error in task py_task: ...
```

**Cause:**

The Python bindings change values with `pythonize` (PyO3 and serde). A value
must map to JSON:

| Python | Rust/JSON |
|--------|-----------|
| `str` | `String` |
| `int` | `i64` / `u64` |
| `float` | `f64` |
| `bool` | `bool` |
| `None` | `null` |
| `dict` | `Object` |
| `list` | `Array` |

`datetime`, `bytes` and custom classes do not map.

**Solution:**

1. Change the value to a JSON type before you set it:
   ```python
   import base64
   from datetime import datetime

   ctx["timestamp"] = datetime.now().isoformat()
   ctx["data"] = base64.b64encode(raw_bytes).decode("utf-8")
   ```
2. Change a custom class to a dict:
   ```python
   ctx["my_obj"] = vars(my_object)
   ```
3. Change a numpy array to a list:
   ```python
   ctx["array"] = my_numpy_array.tolist()
   ```

---

## Performance

### 22. Tasks start slowly

**Symptom:**

Ready tasks wait some seconds before they start. There is a delay between
the end of one task and the start of the next.

**Cause:**

The scheduler polls for ready tasks at `scheduler_poll_interval` (default
100 milliseconds). The delay grows when:

- The interval has a larger value.
- Each database query is slow.

**Solution:**

1. Check the poll interval. The minimum is 10 milliseconds.
   ```rust
   let config = DefaultRunnerConfig::builder()
       .scheduler_poll_interval(Duration::from_millis(50))
       .build()?;
   ```
2. Measure the query time. If each poll takes more than 50 milliseconds, the
   database is the bottleneck:
   ```bash
   RUST_LOG=cloacina::execution_planner=trace cargo run
   ```
3. Make sure that the indexes of `task_executions` exist. The migrations make
   them.
   ```sql
   SELECT indexname FROM pg_indexes WHERE tablename = 'task_executions';
   ```
4. Trigger polls have their own base interval (default 1 second):
   ```rust
   .trigger_base_poll_interval(Duration::from_millis(500))
   ```

---

### 23. High memory use from large contexts

**Symptom:**

The memory of the runner grows while workflows run.

**Cause:**

The runner copies the context for each task. Large values in the context
(JSON objects of many megabytes, encoded files) use memory for each task
that runs.

**Solution:**

1. Keep the context small. Put large data in external storage, and keep only
   a reference in the context:
   ```rust
   context.insert("dataframe_path", serde_json::json!("/data/output/frame_001.parquet"))?;
   ```
2. Remove large values that the later tasks do not need:
   ```rust
   context.remove("intermediate_result");
   ```
3. Watch the context size. The runner writes a warning for a context over
   `context_warn_bytes` (default 1 MiB). It fails a context over
   `context_max_bytes` (default 16 MiB).
4. If memory is low, run fewer tasks at the same time:
   ```rust
   .max_concurrent_tasks(2)
   ```

---

### 24. A cron schedule runs old fire times after downtime

**Symptom:**

After a long downtime, one schedule runs again and again. Each run is for an
older fire time. The newest fire time runs only after the old ones.
`cloacina_schedule_lag_seconds` is high and goes down slowly.

**Cause:**

The schedule has `catchup_policy = "run_all"`. It runs each fire time that it
missed, oldest first, one run at a time. It drops no fire time. The default
policy is `"skip"`.

**Solution:**

1. If the old fire times have no value, declare the schedule with `skip`.
   Use the trigger attribute `catchup`, or `catchup_policy` on an instance.
   To drop a backlog that exists, set `last_run_at` of the schedule row to
   now.
2. If the old fire times must run, let the backlog drain. Each run gets the
   interval of its fire time in `interval_start` and `interval_end`.
3. `cron_max_catchup_executions` does not make the backlog shorter. It is the
   number of missed fire times that the scheduler reads in one pass.

---

## CI and development

### 25. Pre-commit hooks fail

**Symptom:**

The pre-commit hooks refuse a commit.

**Cause:**

The hooks of `.pre-commit-config.yaml` include:

- `fmt` and `cargo-check` on Rust files.
- `insert-license`: the Apache 2.0 license header on each `.rs` file.
- `cargo-machete`, `ruff`, `yamllint`, `codespell` and whitespace checks.

**Solution:**

1. Format the code:
   ```bash
   cargo fmt --all
   ```
2. Add the license header of `LICENSE-HEADER.txt` to each new `.rs` file.
   The `insert-license` hook adds it when it is missing. Then stage the file
   again.
3. Run the lint suite before you commit:
   ```bash
   angreal lint all
   ```
   `angreal ci fast` runs the lint suite and the unit tests, with no Docker.
4. For a Clippy warning, correct the code, or add a specific allow attribute:
   ```rust
   #[allow(clippy::too_many_arguments)]
   fn complex_function(...) { }
   ```

---

### 26. Tutorials or examples do not compile after an API change

**Symptom:**

```
error[E0599]: no method named `old_method` found for struct `...`
```

**Cause:**

An API changed in the engine crates, and the example code is not updated
yet.

**Solution:**

1. Read the current API in the reference pages, or in the source:
   ```bash
   cargo doc --open -p cloacina
   ```
2. Run the tutorial demos to find each break:
   ```bash
   angreal demos tutorials rust 01
   angreal demos tutorials python 01
   ```
3. Read `CHANGELOG.md` for renamed methods and moved types.

---

### 27. Docker services do not start: port in use

**Symptom:**

```
Error starting userland proxy: listen tcp4 0.0.0.0:5432: bind: address already in use
```

**Cause:**

Another process, often a local PostgreSQL or Kafka, uses the port.

**Solution:**

1. Find the process on the port:
   ```bash
   # Linux
   ss -tlnp | grep 5432

   # macOS
   lsof -i :5432
   ```
2. Stop the local service, or map the container to another host port in the
   compose file:
   ```yaml
   services:
     postgres:
       ports:
         - "5433:5432"
   ```
   Then change the database URL:
   ```bash
   export DATABASE_URL="postgresql://user:pass@localhost:5433/cloacina"
   ```
3. The development stack of the repository (`.angreal/docker-compose.yaml`)
   publishes PostgreSQL on host port 15432, to prevent this conflict. The
   harness and the tests use `localhost:15432`.

---

## Service

### 28. Package uploads stay pending

**Symptom:**

You upload a `.cloacina` package (`cloacinactl package upload` or
`POST /v1/tenants/{tenant_id}/workflows`). The upload succeeds, but the
workflow does not become available. `cloacinactl workflow list` does not show
it, and the package row stays at `build_status = 'pending'`.

**Cause:**

A new package starts as `pending`. A compiler (`cloacina-compiler`) must
build it: it compiles a Rust package, and it vendors the dependencies of a
Python package. The compiler polls the database for `pending` rows. With no
compiler, the row does not change, and the server gives no warning. An upload
with the same content as a package that already built starts as `success`.

**Solution:**

1. Run a compiler on the same database:
   ```bash
   cloacinactl compiler start --database-url "$DATABASE_URL"
   ```
   In the Helm chart, `compiler.enabled` is `false` by default. Set it to
   `true`.
2. Check the health and the queue of the compiler:
   ```bash
   cloacinactl compiler status
   ```
   This command reads `[compiler].local_addr` of the configuration file. An
   admin can also call `GET /v1/compiler/status` on the server.

---

### 29. The fleet executor runs nothing

**Symptom:**

The server uses the fleet executor (the default). Executions start, but no
task runs. Executions stay `Pending` or `Running` with no error.

**Cause:**

The fleet executor dispatches only to live agents of the tenant of the work.
If a tenant has no agent, its work waits. `public` is a tenant too: its work
needs agents with an API key of `public`. An agent with the key of another
tenant, or with no tenant, does not run it.

**Solution:**

1. As an admin, read the agent list: `GET /v1/agents`. Make sure that a live
   agent of the tenant exists.
2. Start an agent with an API key of that tenant:
   ```bash
   CLOACINA_API_KEY=<tenant-api-key> cloacina-agent --server http://localhost:8080
   ```
   The agent refuses a key given with `--api-key` and stops at start: set
   `CLOACINA_API_KEY`, or name a file with `--api-key-file`.
3. If each tenant of the server has the same trust as the server, start the
   server with `--single-trust`. The tasks then run in the server process.
   See [Tenant code and the server process](../../explanation/service/security-model/#tenant-code-and-the-server-process).

---

### 30. The server does not start: --default-executor 'default' needs --single-trust

**Cause:**

The in-process executor runs tenant tasks in the server process. Without
single trust, the server runs no tenant code.

**Solution:**

- Do not set `--default-executor`, or set it to `fleet`, and run agents for
  each tenant.
- If each tenant has the same trust as the server, add `--single-trust`
  (`CLOACINA_SINGLE_TRUST=true`, chart value `server.singleTrust=true`).

---

### 31. A workflow is not loaded: not_loaded_reason, or "is refused"

**Cause:**

Without single trust, the server loads a package from the metadata document
that its compiler stored.

- `not_loaded_reason` on the workflow detail tells why the server did not
  load it. The document is not there yet (the compiler describes the package
  on its next pass), or the compiler could not write it.
- `build_status` `failed` with "is refused" in `build_error` names what the
  package uses that runs its code in the server. This is a stream
  accumulator on a native provider, a Python stream accumulator, or a polling
  accumulator in a Rust package.
- A package that an earlier compiler described has the stricter rule of that
  document. It is refused for each bundled native provider, and for each
  Python reactor, graph or accumulator.
- A refusal for a poll trigger comes from a server of a release before
  CLOACINA-T-1077. A refusal for a Python polling accumulator comes from a
  server of a release before CLOACINA-T-1156. Both now poll on agents.

**Solution:**

1. For `not_loaded_reason`, make sure that the compiler of the tenant runs,
   with the version of the server.
2. For a refusal, remove what the reason names, or run the server with
   `--single-trust`. Then publish a new version of the package.
3. For a refusal from the document of an earlier compiler, upgrade the
   compiler and publish a new version.
4. For a package refused for its poll trigger or its Python polling
   accumulator, publish a new version.

---

### 32. A poll trigger does not fire: last_poll_error

**Cause:**

On a server without single trust, each poll runs on an agent of the tenant of
the trigger. `last_poll_error` in `GET /v1/tenants/{tenant_id}/triggers` tells
why the last poll gave no answer:

- The tenant has no live agent.
- Its agents are of a release before poll packets (they do not register
  `job:poll`).
- Each agent is full.
- No answer came within `--fleet-poll-timeout-s` plus 10 seconds.
- The agent refused the poll.
- The trigger returned an error.

Such a poll fires nothing.

**Solution:**

1. Run an agent of the tenant, of this release. With an actuator, the fleet
   loop keeps one agent for a tenant with a poll trigger. With agents that
   register themselves, keep one agent running.
2. If a poll runs past its limit, make the poll faster, or increase
   `--fleet-poll-timeout-s`.
3. `cloacina_fleet_polls_missed_total{reason}` counts the missed polls by
   reason.

---

### 33. A Python polling accumulator sends nothing

**Cause:**

On a server without single trust, the poll function runs on an agent of the
tenant. A poll with no answer sends nothing for that interval. The server
logs `polling accumulator: no value this interval` with the reason:

- The tenant has no live agent.
- Its agents are of a release before accumulator polls (they do not register
  `job:accumulator_poll`).
- Each agent is full.
- No answer came within `--fleet-poll-timeout-s` plus 10 seconds.
- The agent refused the poll.
- The poll function raised an error, or returned a value that is not JSON.

A server with no agent fleet logs `polling accumulator not polled`. If the
poll function returns `None`, there is no change, and it sends nothing.

**Solution:**

1. Run an agent of the tenant, of this release. With an actuator, the fleet
   loop keeps one agent for a tenant with a loaded polling accumulator. With
   agents that register themselves, keep one agent running.
2. `cloacina_accumulator_polls_total{outcome}` shows the result of each
   poll: `emit`, `skip`, `missed`, `in_flight`.

---

### 34. Pagination: total is the page size

**Symptom:**

A script pages through `GET /v1/tenants/{tenant_id}/executions` (or another
list endpoint) and uses `total` to stop. It stops after the first page, or it
does not stop.

**Cause:**

A list envelope is `{"items": [...], "total": N}`. `total` is the number of
items on the returned page, not the number of rows of the table.

**Solution:**

Page with `limit` and `offset`. Stop when a page has fewer items than
`limit`:

```bash
cloacinactl execution list --limit 50 --offset 0
cloacinactl execution list --limit 50 --offset 50
```

---

### 35. cloacinactl refuses config.toml

**Symptom:**

Each `cloacinactl` command stops with an error such as:

```text
Error: config file /home/robin/.cloacina/config.toml: TOML parse error at line 4, column 1
  |
4 | single_trus = true
  | ^^^^^^^^^^^
unknown field `single_trus`, expected one of `default_executor`, `single_trust`, ...
```

**Cause:**

The configuration schema refuses unknown fields. One unknown or misspelled
key, a value of the wrong type, or bad TOML makes the file fail to parse.
The command then stops. It does not use the defaults.

**Solution:**

1. Open the file at the line that the error names. Correct or remove the
   key. The error lists the valid keys of the section. The
   [CLI Reference](../cli/#configuration-file) gives each key.
2. Run the command again.
3. To change a value later, use `cloacinactl config set` and
   `cloacinactl config profile set`. They write only known keys.

---

## Quick reference: error to solution

| Error message | Section |
|---|---|
| `database is locked` | [#2 SQLite](#2-database-is-locked-with-sqlite) |
| `Connection pool error: ...` | [#3 Connection pool](#3-all-connections-of-the-pool-are-in-use) |
| `Workflow not found: X` | [#5 Workflow not found](#5-workflow-not-found-after-registration) |
| `Task timeout: X exceeded Ys` | [#8 Timeouts](#8-task-timeout-or-workflow-timeout) |
| `Workflow timeout after Xs` | [#8 Timeouts](#8-task-timeout-or-workflow-timeout) |
| `Serialization error: ...` | [#7 Context serialization](#7-context-serialization-errors) |
| `Circular dependency detected` | [#9 No progress](#9-a-workflow-does-not-progress) |
| `missing input: source 'X' not found in cache` | [#12 Source not in cache](#12-a-source-is-not-in-the-cache) |
| `Package already exists: X vY` | [#18 Package already exists](#18-package-already-exists) |
| `Segmentation fault` when you import cloaca | [#19 SIGSEGV on import](#19-importerror-or-sigsegv-when-you-import-cloaca) |
| `Unknown database URL` | [#20 Backend features](#20-the-wheel-does-not-support-a-database-url) |
| `schema "X" does not exist` | [#13 Tenant schema](#13-schema-does-not-exist) |
| `a bin target must be available` | [#16 Library crates](#16-a-bin-target-must-be-available-for-cargo-run) |
| Upload stays at `build_status = 'pending'` | [#28 No compiler](#28-package-uploads-stay-pending) |
| The fleet executor runs nothing | [#29 No agents of the tenant](#29-the-fleet-executor-runs-nothing) |
| Pagination stops early or does not stop | [#34 `total` is the page size](#34-pagination-total-is-the-page-size) |
| `Error: config file ...: TOML parse error` | [#35 Config refused](#35-cloacinactl-refuses-configtoml) |

---

## More help

If this page does not cover your problem:

1. Turn on verbose logs:
   ```bash
   RUST_LOG=cloacina=debug,cloacina::executor=trace cargo run
   ```
2. Read the error types in `crates/cloacina/src/error.rs`.
3. Search the issues of the GitHub repository.
4. For a SIGSEGV, run the program in a debugger or with a sanitizer:
   ```bash
   # AddressSanitizer (nightly only)
   RUSTFLAGS="-Z sanitizer=address" cargo +nightly test

   # In GDB
   gdb --args cargo test my_failing_test
   ```
