---
title: "09 — Working with the Workflow Registry"
description: "Build a .cloacina package, register it through the DAL, and execute it once from a registry-backed runner"
sidebar:
  order: 19
---

This tutorial is **optional**. You do not need it for tutorials 10–13.
The earlier tutorials run workflows that you compile into your own binary.
In this tutorial, you register a *packaged* workflow in the **workflow registry** of Cloacina.
Then a runner loads the package at runtime and executes the workflow one time.
You do not compile your application again.

The registry stores `.cloacina` packages. A `DefaultRunner` reconciles the registry and runs the workflows in it.
If you do not need packages that load at runtime, go to
[10 — Your First Computation Graph](../10-computation-graph/).
For how the registry keeps versions, see
[Workflow Versioning](../../../explanation/engine/workflow-versioning/).

This tutorial uses the Rust API only.

## What you learn

- How to build a `.cloacina` package from a workflow project in code
- How to register a package through the DAL (data access layer), with `workflow_registry().register_workflow_package`
- How to set up a `DefaultRunner` with the registry reconciler on
- How to execute a workflow from the registry one time and read the result

## Prerequisites

- A checkout of the Cloacina repository, and a Rust toolchain
- For background on packages: [Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/).
  It tells about the `package.toml` format and the steps to build a package.

## The complete example

The full source is in [`examples/features/workflows/registry-execution`](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/registry-execution).
The example is its own Cargo workspace. To run it from the root of the repository, use this command:

```bash
cargo run --manifest-path examples/features/workflows/registry-execution/Cargo.toml
```

The steps below show each part of the example.

---

## Step 1: Build the `.cloacina` package

The registry stores packaged workflows, so first make a package.
This code packages the `simple-packaged` example project with
`cloacina::packaging::package_workflow`, and returns the bytes of the package.
`find_workspace_root` is a helper function in the example.

```rust
async fn build_package() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let workspace_root = find_workspace_root()?;
    let project_path = workspace_root.join("examples/features/workflows/simple-packaged");

    let temp_dir = TempDir::new()?;
    let output_path = temp_dir.path().join("package.cloacina");

    cloacina::packaging::package_workflow(project_path, output_path.clone())?;

    Ok(tokio::fs::read(output_path).await?)
}
```

Call it from `main`:

```rust
println!("📦 Building workflow package...");
let package_data = build_package().await?;
println!("✅ Package built: {} bytes", package_data.len());
```

**Result:** the package bytes are in memory. The program prints the size, for example `✅ Package built: 1065567 bytes`.

## Step 2: Set up a database

The registry keeps the package metadata in a Cloacina database. With database storage, it also keeps the package file there.
Use a new SQLite file. Then an old execution cannot dispatch an old package before the reconciler loads the new one:

```rust
let db_path = "/tmp/cloacina_demo.db";
let _ = std::fs::remove_file(db_path);
let db_url = format!("sqlite://{}", db_path);

let database = Database::new(&db_url, "", 5);
database
    .run_migrations()
    .await
    .map_err(|e| format!("Migration error: {}", e))?;
```

**Result:** a SQLite database at `/tmp/cloacina_demo.db` with all migrations. The registry and the runner use this database.

## Step 3: Register the package through the DAL

Create a `DAL` and select a storage backend. Then get a registry DAL, and call
`register_workflow_package` with the package bytes:

```rust
// Create the DAL and choose a storage backend.
let dal = cloacina::dal::DAL::new(database.clone());

// Database storage — stores binary data in the workflow_registry table.
let storage = cloacina::dal::UnifiedRegistryStorage::new(database.clone());

// Filesystem storage is also available:
// let storage = cloacina::dal::FilesystemRegistryStorage::new(storage_path);

let mut registry_dal = dal.workflow_registry(storage);

match registry_dal.register_workflow_package(package_data).await {
    Ok(package_id) => {
        println!("✅ Package registered with DAL ID: {}", package_id);
    }
    Err(RegistryError::PackageExists { package_name, version }) => {
        println!(
            "⚠️  Package already exists: {} v{} - continuing with existing package",
            package_name, version
        );
    }
    Err(e) => return Err(e.into()),
};
```

**Result:** the registry has the package. The program prints `✅ Package registered with DAL ID: ...`.
If the package is already in the registry, the `PackageExists` arm prints a message and the program continues.

To make sure that the registry has the package, list the packages:

```rust
let packages = registry_dal.list_packages().await?;
for package_info in &packages {
    println!(
        "  - Package {} (v{}) - ID: {}",
        package_info.package_name, package_info.version, package_info.id
    );
}
```

**Result:** one or more packages, for example `- Package simple-packaged-demo (v0.1.0) - ID: ...`.

:::caution[A package needs a build before it loads]
The registry writes a new package with the build status `pending`.
The reconciler loads only packages with the build status `success`.
A `cloacina-compiler` on the same database builds pending packages and sets the status.
The `cloacina-compiler` binary of a release supports only PostgreSQL.
See [Use cloacina-compiler Locally](../../../how-to/service/use-cloacina-compiler-locally/).
:::

## Step 4: Make a runner with the registry reconciler

The fields of `DefaultRunnerConfig` are private, so use its builder. Turn on the
registry reconciler. Set the same storage backend that you used in Step 3.
For database storage on SQLite, the value is `sqlite`. The default is `filesystem`.

```rust
let config = DefaultRunnerConfig::builder()
    .enable_registry_reconciler(true)
    .registry_storage_backend("sqlite")
    .build()
    .unwrap();

let runner = DefaultRunner::with_config(&db_url, config).await?;
```

The reconciler runs in the background. It reads the registry, loads the workflow metadata, and
registers the tasks of the workflow in the runtime. Wait for the first reconciliation to finish before you execute the workflow:

```rust
let workflow_name = "data_processing"; // the workflow exported by simple-packaged
tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
```

**Result:** a running `DefaultRunner` that knows about the registered workflow.

## Step 5: Execute the workflow once

Make a context and execute the workflow by its name. The runner finds the workflow in the tasks that it loaded from the registry:

```rust
let mut context = Context::new();
context.insert("demo", serde_json::json!("registry-execution"))?;

let result = runner.execute(workflow_name, context).await?;

println!("✅ Workflow executed successfully!");
println!("   Execution ID: {}", result.execution_id);
println!("   Status: {:?}", result.status);
```

**Result:** the runner executes the workflow from the registry. The output is similar to this:

```
🚀 Executing workflow from registry...
🔍 Collecting data...
✅ Collected 1000 records
⚙️  Processing data...
✅ Processed 950 valid records
📊 Generating report...
✅ Report generated successfully

✅ Workflow executed successfully!
   Execution ID: 87654321-4321-8765-cba9-876543210987
   Status: Completed
```

## Step 6: Shut down

Always shut down the runner, so that its background processes stop:

```rust
runner.shutdown().await?;
```

**Result:** the runner stops. The database at `/tmp/cloacina_demo.db` keeps the registered package.

---

## Where to go next

You registered a package and executed its workflow one time from the registry.
The example source also puts the registered workflow on a cron schedule with
`runner.register_cron_workflow(...)`, and prints execution statistics. See the
[full example](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/registry-execution)
and [Cron Scheduling](../05-cron-scheduling/). For how the
registry keeps workflow versions, see
[Workflow Versioning](../../../explanation/engine/workflow-versioning/).

---

Prev: [08 — Task Deferral](../08-task-deferral/) ·
Next: [10 — Your First Computation Graph](../10-computation-graph/)
