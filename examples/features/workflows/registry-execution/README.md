# Registry Execution Demo

This example runs a packaged workflow from the workflow registry of an
embedded runner, on SQLite.

## What it does

1. **Packs a .cloacina package** from the `simple-packaged` example (a source
   archive).
2. **Registers the package** in the workflow registry of a new SQLite
   database (`/tmp/cloacina_demo.db`). The registry stores it with build
   status `pending`.
3. **Compiles the package.** The registry lists a package, and the reconciler
   loads it, only after its build succeeds. On a server the compiler service
   does this step. Here the example runs `cargo build --lib` on
   `simple-packaged` and records the build with `claim_next_build` and
   `mark_build_success`. `simple-packaged` names its cloacina dependencies by
   crates.io version; the build patches them to the crates of this workspace,
   as the compiler's `--dev-workspace` does.
4. **Lists the package and reads it back** from the registry.
5. **Starts a `DefaultRunner`** with the registry reconciler on the same
   database. The reconciler loads the compiled library.
6. **Executes the workflow** `data_processing` and prints the result.
7. **Registers a cron schedule** (every 30 seconds), runs for 20 seconds, and
   prints the cron statistics.

The example needs `cargo` on the `PATH`. The first run compiles the
dependencies of `simple-packaged` into `simple-packaged/target/`.

## Running the demo

```bash
cd examples/features/workflows/registry-execution
cargo run
```

Or from the repository root: `angreal demos features registry-execution`.

## Expected output

The IDs, the times and the cron statistics change from run to run. The block
leaves out the log lines, the output of cargo and the lines the tasks print.

```
🚀 Cloacina Registry Execution Demo

📦 Building workflow package...
✅ Package built: 4667 bytes

📋 Setting up shared database...
📋 Using fresh database at: /tmp/cloacina_demo.db
📋 Registering workflow package using DAL system...
✅ Package registered with DAL ID: <uuid>

🔨 Compiling the package (cargo build)...
✅ Build recorded: the package is ready to load

🔍 Available workflows:
  - Package simple-packaged-demo (v0.1.0) - ID: <uuid>

📥 Getting workflow from registry...
✅ Workflow loaded: simple-packaged-demo v0.1.0

▶️  Setting up execution environment with shared database...
⏳ Waiting for registry reconciler to load workflow...
   Waiting for reconciler startup and task registration (30 seconds)...
🔍 Checking if workflow is available for execution...
✅ Workflow is available for execution
🚀 Executing workflow from registry...
✅ Workflow executed successfully!
   Execution ID: <uuid>
   Status: Completed

⏰ Setting up cron scheduling for automated workflow execution...
✅ Cron schedule registered (ID: <uuid>) - workflow will run every 30 seconds
🕐 Running scheduled executions for 20 seconds (you can monitor the logs)...
⏰ Demo time completed

📊 Gathering execution statistics...
📈 Execution Statistics (last hour):
   Total executions: 0
   ...
🎉 Registry Execution Demo with Cron Scheduling complete!
```

If a step fails (no package listed, the workflow not loaded, a failed
build), the example stops with an error and a non-zero exit code.

## Architecture

The demo uses:
- `UnifiedRegistryStorage`, which stores the package archive in the database
- SQLite for the registry, the metadata and the execution state
- `DefaultRunner` with the registry reconciler (`registry_storage_backend("sqlite")`)
- The `simple-packaged` example as the workflow to execute
