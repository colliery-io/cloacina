---
title: "09 — Working with the Workflow Registry"
description: "Build a .cloacina package, register it through the DAL, and execute it once from a registry-backed runner"
sidebar:
  order: 19
---

This tutorial is **optional**. You do not need it for tutorials 10–13.
The earlier tutorials run workflows that you compile into your own binary.
In this tutorial, you register a *packaged* workflow in the **workflow registry**.
Then a runner loads the package at runtime and executes the workflow, with no new compile of your application.
For how the registry keeps versions, see [Workflow Versioning](../../../explanation/engine/workflow-versioning/).

This tutorial uses the Rust API only. The code is from
[`examples/features/workflows/registry-execution`](https://github.com/colliery-io/cloacina/tree/main/examples/features/workflows/registry-execution).

:::caution[A package needs a build before it loads]
The registry writes a new package with the build status `pending`.
The reconciler loads only packages with the build status `success`, and `list_packages` lists only those.
A `cloacina-compiler` on the same database builds pending packages and sets the status.
The `cloacina-compiler` binary of a release supports only PostgreSQL. Thus use a PostgreSQL
database, and run a compiler on it (see [Use cloacina-compiler Locally](../../../how-to/service/creating-your-first-package/)).
On SQLite, the package stays `pending` and the runner does not load it.
:::

## Prerequisites

- A checkout of the Cloacina repository, and a Rust toolchain
- A PostgreSQL database, and a `cloacina-compiler` that uses it
- For background on packages: [Packaging Python Workflows](../../../how-to/embed/packaging-python-workflows/)

## Step 1: Build the `.cloacina` package

This code packages the `simple-packaged` example project with
`cloacina::packaging::package_workflow`, and returns the bytes of the package.
`find_workspace_root` is a helper function in the example.

```rust
async fn build_package() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let project_path = find_workspace_root()?.join("examples/features/workflows/simple-packaged");
    let temp_dir = TempDir::new()?;
    let output_path = temp_dir.path().join("package.cloacina");

    cloacina::packaging::package_workflow(project_path, output_path.clone())?;
    Ok(tokio::fs::read(output_path).await?)
}
```

## Step 2: Set up the database

The registry keeps the package metadata in a Cloacina database. With database storage, it also keeps the package file there.
Run the migrations:

```rust
let database = Database::new(&db_url, "", 5);
database.run_migrations().await.map_err(|e| format!("Migration error: {}", e))?;
```

## Step 3: Register the package through the DAL

Create a `DAL` and select a storage backend. Then get a registry DAL, and call
`register_workflow_package` with the package bytes. The trait `RegistryDal`
gives the `DAL` its method `workflow_registry`:

```rust
use cloacina::registry::RegistryDal;

let dal = cloacina::dal::DAL::new(database.clone());

// Database storage: the package bytes go in the workflow_registry table.
// FilesystemRegistryStorage::new(path) is the other choice.
let storage = cloacina::dal::UnifiedRegistryStorage::new(database.clone());
let mut registry_dal = dal.workflow_registry(storage);

let package_id = registry_dal.register_workflow_package(build_package().await?).await?;
```

If the registry has the same package name and version, the call returns `RegistryError::PackageExists`. The package has the build status `pending`.

## Step 3b: Compile the package

The registry lists a package, and the reconciler loads it, only after its build
succeeds. On a server, `cloacina-compiler` builds each pending package. The
`cloacina-compiler` binary of a release supports only PostgreSQL. With SQLite,
the example builds the library itself and records the build on the registry:

```rust
println!("🔨 Compiling the package (cargo build)...");
let library = compile_package()?;
registry_dal
    .claim_next_build()
    .await?
    .ok_or("no pending build to claim")?;
registry_dal.mark_build_success(package_id, library).await?;
```

`compile_package` is a helper function in the example. It runs
`cargo build --lib` on `simple-packaged` and returns the bytes of the library.
`simple-packaged` names its cloacina dependencies by crates.io version. The
helper patches them to the crates of the repository with
`--config patch.crates-io.<crate>.path=...`, as the `--dev-workspace` option of
the compiler does. `mark_build_success` opens the library, reads its workflow
metadata, and sets the build status to `success`.

The package then has the build status `success`. To build packages with the
compiler service on PostgreSQL, see
[Use cloacina-compiler Locally](../../../how-to/service/use-cloacina-compiler-locally/).

## Step 4: Make a runner with the registry reconciler

The fields of `DefaultRunnerConfig` are private, so use `DefaultRunnerConfig::builder()`. Turn on the
registry reconciler. Set the same storage backend that you used in Step 3. The default is `filesystem`.

```rust
let config = DefaultRunnerConfig::builder()
    .enable_registry_reconciler(true)
    .registry_storage_backend("postgres")
    .build()?;

let runner = DefaultRunner::with_config(&db_url, config).await?;
```

The reconciler runs in the background. It reads the registry and registers the tasks of
each built workflow in the runtime. Wait for the first reconciliation before you execute the workflow.

## Step 5: Execute the workflow and shut down

`simple-packaged` exports the workflow `data_processing`:

```rust
let mut context = Context::new();
context.insert("demo", serde_json::json!("registry-execution"))?;

let result = runner.execute("data_processing", context).await?;
println!("Status: {:?}", result.status);

runner.shutdown().await?;
```

Always shut down the runner, so that its background processes stop. The database keeps the registered package.

Next: [10 — Your First Computation Graph](../10-computation-graph/)
