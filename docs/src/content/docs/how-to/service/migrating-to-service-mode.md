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

## What changes

| Aspect | Library mode | Service mode |
|--------|-------------|--------------|
| Crate | `bin` or `lib` | A library. The compiler adds the `cdylib` crate type and the `packaged` feature when it builds |
| Dependencies | `cloacina` (the full crate) | `cloacina-workflow` (features `packaged` and `macros`) and `cloacina-workflow-plugin` |
| Registration | `inventory::submit!` entries | The [`package!()`](../../../reference/package-shell-macro/) shell macro writes the entry points |
| Runtime | Your `#[tokio::main]` | The server loads and runs the workflow |
| Build | `cargo build` | `cloacinactl package pack` puts the source in an archive; the compiler compiles it |

## Step 1: Change the crate to a library crate

Move your workflow module from `src/main.rs` to `src/lib.rs`, and add a
`package.toml` next to `Cargo.toml`. Do **not** add a `build.rs` or a
`[lib] crate-type`.

## Step 2: Update Cargo.toml

Replace the dependencies:

```toml
[features]
default = ["packaged"]
packaged = []

[dependencies]
cloacina-workflow = { version = "0.15", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.15"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

Remove `cloacina`, `tokio` and `async-trait`, and all `[lib]`
and `[build-dependencies]` entries. The host gives the runtime, and the shell
macro gives its own runtime dependencies. This file is the same as the
`Cargo.toml` that `cloacinactl package new --lang rust` writes.

## Step 3: Add a package.toml

The minimum is a name, a version and a `[metadata]` table:

```toml
[package]
name = "my-workflow"
version = "0.1.0"

[metadata]
workflow_name = "data_processing"
description = "Data processing workflow"
```

## Step 4: Update the workflow code

1. Add the shell macro at the crate root.
2. Import from `cloacina_workflow`, not from `cloacina`.
3. Make the module and the task functions `pub`.
4. Remove the `main()` function and the `DefaultRunner`.

```rust
use cloacina_workflow::{task, workflow, Context, TaskError};

cloacina_workflow_plugin::package!();

#[workflow(name = "data_processing", description = "Data processing workflow")]
pub mod data_processing {
    use super::*;

    #[task]
    pub async fn extract(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("data", serde_json::json!(42))?;
        Ok(())
    }
}
```

The `package!()` line has no cfg gate: the compiler adds the `packaged`
feature that it expands under.

## Step 5: Pack the source

Put the source directory in a `.cloacina` package:

```bash
cloacinactl package pack ./my-workflow
```

This command writes `my-workflow-0.1.0.cloacina` in the current directory, with the source and
the resolved `package.toml`. See
[Creating Your First Package](../creating-your-first-package/).

## Step 6: Deploy

Upload the package to the server:

```bash
cloacinactl --tenant my_tenant package upload my-workflow-0.1.0.cloacina
```

The server needs a running `cloacina-compiler` to build a Rust package. The
daemon (`cloacinactl daemon`) does not compile packages, so it does not load a
Rust package from its watch directory.

## Step 7: Keep the local tests

Add the full `cloacina` crate as a development dependency:

```toml
[dev-dependencies]
cloacina = { version = "0.15", features = ["macros", "sqlite"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Then add tests in the library that run the workflow with a `DefaultRunner`:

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

Run them with `cargo test --lib --no-default-features`. A `DefaultRunner` does not find a workflow that you build with the `packaged` feature. [Test a packaged Rust crate](../../embed/testing-workflows/#test-a-packaged-rust-crate) gives the cause and a full example.

## See Also

- [Packaged Workflows Tutorial](../../../tutorials/service/03-packaged-workflows/): a step-by-step packaging guide
- [Workflow Registry Tutorial](../../../tutorials/embed/09-workflow-registry/): how to manage packages in the registry
- [Packages and the FFI Boundary](../../../explanation/engine/packaging/): how the dynamic loader works, and why
