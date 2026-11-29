---
title: "Migrating from Library to Service Mode"
description: "How to convert an embedded Rust workflow into a packaged workflow for deployment to the server"
sidebar:
  order: 55
---

This guide changes an embedded Rust workflow into a packaged workflow that you
can deploy. In **library mode** (embedded), your application owns the Tokio
runtime and calls Cloacina directly. In **service mode** (packaged), the
compiler compiles the workflow into a shared library, and the server loads it.

## Prerequisites

- A workflow from the embedded tutorials 1 to 4
- Knowledge of [Packaged Workflows](../../../tutorials/service/03-packaged-workflows/)

## What Changes

| Aspect | Library Mode | Service Mode |
|--------|-------------|--------------|
| Macro | `#[workflow]` | `#[workflow]` (the same), and a one-line `cloacina_workflow_plugin::package!()` shell in `lib.rs` |
| Crate type | `bin` or `lib` | `cdylib`. You do not declare it: the compiler adds the `cdylib` crate type and the `packaged` feature when it builds |
| Dependencies | `cloacina` (the full crate) | `cloacina-workflow` (features `packaged` and `macros`) and `cloacina-workflow-plugin` |
| Registration | `inventory::submit!` entries, which `seed_from_inventory()` loads into `Runtime` at start | FFI (foreign function interface) vtable exports (11 methods, indices 0 to 10), loaded at run time. The [`cloacina_workflow_plugin::package!()`](../../../reference/package-shell-macro/) shell macro writes the entry points |
| Runtime | Your `#[tokio::main]` | The server loads and runs the workflow |
| Build | `cargo build` | `cloacinactl package pack` puts the source in an archive; the compiler compiles it |

## Step 1: Change the crate to a library crate

Move your workflow module from `main.rs` to `lib.rs`:

**Before** (library mode):
```
my-workflow/
├── Cargo.toml
└── src/
    └── main.rs     # contains #[workflow] + #[tokio::main]
```

**After** (service mode):
```
my-workflow/
├── Cargo.toml
├── package.toml    # package manifest (name/version + [metadata])
└── src/
    └── lib.rs      # contains package!() + #[workflow]
```

Do **not** add a `build.rs`, a `[lib] crate-type` or a `[features]` table.
The compiler adds the `cdylib` crate type and the `packaged` feature when it
builds the package.

## Step 2: Update Cargo.toml

Replace the full `cloacina` crate with the packaged dependencies. The
**After** file is the full shell. Do not add a `build.rs` or a `cloacina-build`
build dependency. The shell macro gives its runtime dependencies (async-trait,
chrono, computation-graph), so you do not add them.

**Before:**
```toml
[package]
name = "my-workflow"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina = { version = "0.12", features = ["macros", "sqlite"] }
async-trait = "0.1"
serde_json = "1.0"
tokio = { version = "1", features = ["full"] }
```

**After:**
```toml
[package]
name = "my-workflow"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-workflow = { version = "0.12", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.12"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

Key changes:
- **`cloacina-workflow` with the `packaged` and `macros` features**: the packaged API and the workflow and task macros.
- **`cloacina-workflow-plugin`**: the `package!()` shell macro.
- **Removed**: `cloacina`, `tokio`, `async-trait`, and all `[lib]`, `[features]` and `[build-dependencies]` entries. The host gives the runtime, and the compiler adds the build settings.

This file is the same as the `Cargo.toml` that `cloacinactl package new --lang rust` writes.

## Step 3: Add a package.toml

A package has a `package.toml` manifest next to `Cargo.toml`. The minimum is a
name, a version and a `[metadata]` table. The resolver supplies the interface
header and finds the language from the crate layout:

```toml
[package]
name = "my-workflow"
version = "0.1.0"

[metadata]
workflow_name = "data_processing"
description = "Data processing workflow"
```

## Step 4: Update the workflow code

1. Add the `cloacina_workflow_plugin::package!()` shell macro at the crate root.
2. Remove the `main()` function.
3. Keep the `#[workflow]` module.

**Before** (`main.rs`):
```rust
use cloacina::*;

#[workflow(
    name = "data_processing",
    description = "Data processing workflow"
)]
mod data_processing {
    use super::*;

    #[task]
    async fn extract(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("data", serde_json::json!(42))?;
        Ok(())
    }

    #[task(dependencies = ["extract"])]
    async fn transform(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let data = context.get("data").unwrap().as_i64().unwrap();
        context.insert("result", serde_json::json!(data * 2))?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runner = DefaultRunner::new(":memory:").await?;
    let result = runner.execute("data_processing", Context::new()).await?;
    println!("Result: {:?}", result.status);
    Ok(())
}
```

**After** (`lib.rs`):
```rust
use cloacina_workflow::{task, workflow, Context, TaskError};

// Makes this crate a Cloacina plugin. It has no cfg gate:
// the compiler adds the `packaged` feature that it expands under.
cloacina_workflow_plugin::package!();

#[workflow(
    name = "data_processing",
    description = "Data processing workflow"
)]
pub mod data_processing {
    use super::*;

    #[task]
    pub async fn extract(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("data", serde_json::json!(42))?;
        Ok(())
    }

    #[task(dependencies = ["extract"])]
    pub async fn transform(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let data = context.get("data").unwrap().as_i64().unwrap();
        context.insert("result", serde_json::json!(data * 2))?;
        Ok(())
    }
}
```

Key differences:
- `cloacina_workflow_plugin::package!()` is at the crate root.
- The imports come from `cloacina_workflow`, not from `cloacina`.
- The module and the functions are `pub`.
- There is no `main()`: the host gives the runtime.
- There is no `DefaultRunner`: the host runs the executions.

## Step 5: Pack the source

Put the source directory in a `.cloacina` package:

```bash
cloacinactl package pack ./my-workflow
```

This command writes `./my-workflow/my-workflow.cloacina`. To write the file to
a different path, add `--out <file>`. The archive holds the source and the
resolved `package.toml`. After the upload, the compiler compiles it and adds
the `cdylib` crate type and the `packaged` feature. For the full sequence, see
the [Packaged Workflows Tutorial](../../../tutorials/service/03-packaged-workflows/).

## Step 6: Deploy

Upload the package to the server:

```bash
cloacinactl --tenant my_tenant package upload ./my-workflow/my-workflow.cloacina
```

Or upload it with the HTTP API:

```bash
curl -X POST \
  -H "Authorization: Bearer $API_KEY" \
  -F "file=@my-workflow/my-workflow.cloacina" \
  https://cloacina.example.com/v1/tenants/my_tenant/workflows
```

The server needs a running `cloacina-compiler` to build a Rust package. The
daemon (`cloacinactl daemon`) does not compile packages, so it does not load a
Rust package from its watch directory.

## Step 7: Keep the local tests

Add the full `cloacina` crate as a development dependency:

```toml
[dev-dependencies]
cloacina = { version = "0.12", features = ["macros", "sqlite"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Then add tests that run the workflow with a `DefaultRunner`:

```rust
#[cfg(test)]
mod tests {
    use cloacina::executor::{WorkflowExecutor, WorkflowStatus};
    use cloacina::DefaultRunner;
    use cloacina_workflow::Context;

    #[tokio::test]
    async fn test_workflow_executes() {
        let runner = DefaultRunner::new(":memory:").await.unwrap();
        let result = runner
            .execute("data_processing", Context::new())
            .await
            .unwrap();
        assert_eq!(result.status, WorkflowStatus::Completed);
        runner.shutdown().await.unwrap();
    }
}
```

## Checklist

- [ ] `Cargo.toml` uses `cloacina-workflow` (`packaged`, `macros`) and `cloacina-workflow-plugin`, not `cloacina`
- [ ] There is no `build.rs`, no `[lib] crate-type` and no `[features]` table (the compiler adds them)
- [ ] `cloacina_workflow_plugin::package!()` is at the crate root
- [ ] `package.toml` has `[metadata].workflow_name`
- [ ] The module and the functions are `pub`
- [ ] There is no `main()` in `lib.rs`
- [ ] `cloacinactl package pack ./my-workflow` writes a `.cloacina` archive
- [ ] The tests pass with `cargo test`

## See Also

- [Packaged Workflows Tutorial](../../../tutorials/service/03-packaged-workflows/): a step-by-step packaging guide
- [Workflow Registry Tutorial](../../../tutorials/embed/09-workflow-registry/): how to manage packages in the registry
- [FFI System](../../../explanation/engine/ffi-system/): how the dynamic loader works
- [Packaged Workflow Architecture](../../../explanation/engine/packaged-workflow-architecture/): the reasons for the design
