---
title: "03 — Packaged Workflows"
description: "Make workflow packages that you can distribute, with the packaged workflow system"
sidebar:
  order: 13
---

In this tutorial, you write a Rust workflow package from the standard scaffold.
You learn how the compiler adds the build settings to the package.
Then you pack the package, upload it, let the server compile it and execute it.

## Prerequisites

- You completed [01 — Deploy a Server](../01-deploy-a-server/).
  You need the server, the compiler, the `acme` tenant and the profile from that tutorial.
- You know Rust and Cargo projects.
- The `cloacinactl`, `cloacina-server` and `cloacina-compiler` binaries on your `PATH`.
- A code editor.

## Time Estimate
15-20 minutes

## What Are Workflow Packages?

A `.cloacina` package is a **source archive** (tar + bzip2).
After the upload, the `cloacina-compiler` service compiles the shared library of a Rust package.
You do not build or send a cdylib yourself. See
[Packaged Workflow Architecture](../../../explanation/engine/packaged-workflow-architecture/)
for the full reasons and trade-offs.

## Step 1: Make the package from the scaffold

`cloacinactl package new` writes the standard source tree:

```bash
cloacinactl package new data-pipeline --lang rust
# created rust workflow package at data-pipeline
# next: cloacinactl package validate data-pipeline
```

The directory structure is:

```
data-pipeline/
├── Cargo.toml
├── package.toml
└── src/
    └── lib.rs           # Note: lib.rs, not main.rs!
```

Look at the generated `Cargo.toml`. It is the **full** build configuration:

```toml
[package]
name = "data-pipeline"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-workflow = { version = "0.12", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.12"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

:::caution[The compiler adds the build settings]
The file has **no** `[lib] crate-type`, no `[features]` section, no `build.rs` and no build-dependencies.
At build time, the `cloacina-compiler` service adds `crate-type = ["cdylib", "rlib"]` and the `packaged` feature.
Older documents showed packages that declared these settings. Packages do not use that model now.
A package has only the dependencies above and your workflow source.
:::

Next to `Cargo.toml` is `package.toml`, the package manifest. The server reads it at upload:

```toml
[package]
name = "data-pipeline"
version = "0.1.0"

[metadata]
workflow_name = "data_pipeline"
description = "data-pipeline workflow"
```

## Step 2: Read the packaged workflow

Open `src/lib.rs`. The scaffold makes a workflow with two tasks:

```rust
use cloacina_workflow::{task, workflow};
use cloacina_workflow::{Context, TaskError};

cloacina_workflow_plugin::package!();

#[workflow(name = "data_pipeline", description = "data-pipeline workflow")]
pub mod data_pipeline_wf {
    use super::*;

    #[task(id = "hello", dependencies = [])]
    pub async fn hello(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("hello", serde_json::json!("world"))?;
        Ok(())
    }

    #[task(id = "goodbye", dependencies = ["hello"])]
    pub async fn goodbye(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("done", serde_json::json!(true))?;
        Ok(())
    }
}
```

Two things make this different from an embedded workflow:

1. **`cloacina_workflow_plugin::package!();`** is at the crate root. This macro makes the FFI
   (foreign function interface) vtable that a server uses to load the compiled library at runtime.
   Each Rust package has exactly this one line.
2. The workflow and task definitions are the **same** as in the embedded form.
   They use the same `#[workflow]` module, `#[task]` attributes and `Context` API.

## Step 3: Extend the workflow

Replace the two tasks with three tasks, so that the package does more work.
Edit `src/lib.rs`, and make the body of the module this:

```rust
    #[task(id = "collect_data", dependencies = [], retry_attempts = 2)]
    pub async fn collect_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("records", serde_json::json!(1000))?;
        Ok(())
    }

    #[task(id = "process_data", dependencies = ["collect_data"], retry_attempts = 3)]
    pub async fn process_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let records = context.get("records").cloned().unwrap_or_default();
        context.insert("processed", records)?;
        Ok(())
    }

    #[task(id = "generate_report", dependencies = ["process_data"])]
    pub async fn generate_report(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("report_done", serde_json::json!(true))?;
        Ok(())
    }
```

Optionally, build the package locally to find errors before the upload. The compiler builds it again after the upload.

```bash
cloacinactl package build data-pipeline
```

## Step 4: Validate and pack

```bash
cloacinactl package validate data-pipeline
cloacinactl package pack data-pipeline
# data-pipeline-0.1.0.cloacina
```

`validate` examines the source tree against the standard format. It does not upload.
`pack` makes the `.cloacina` source archive in the current directory, and prints its path.

## Step 5: Upload and let the compiler build

Each package needs a running `cloacina-compiler` service. If no compiler runs, an uploaded package stays at
`build_status = pending`. If the compiler from tutorial 01 does not run, start it on the same database as your server:

```bash
cloacinactl compiler start --database-url "$DATABASE_URL"
```

Upload the package. The command uses the profile from tutorial 01:

```bash
cloacinactl package upload data-pipeline-0.1.0.cloacina --tenant acme
```

The compiler claims the pending row, runs the cargo build with the added settings, and writes the result back.
To watch it, run this command:

```bash
cloacinactl compiler status
```

When the build is successful, the reconciler of the server loads the package after some seconds.
Then the workflow is in the list:

```bash
cloacinactl workflow list --tenant acme
```

## Step 6: Run the workflow

```bash
echo '{}' > /tmp/ctx.json
cloacinactl workflow run data_pipeline --tenant acme --context /tmp/ctx.json
# <execution-id>

cloacinactl execution status <execution-id> --tenant acme
```

When the three tasks complete, the `status` field is `Completed`.

## Variations

- **`package publish`** does build, pack and upload in one command: `cloacinactl package publish data-pipeline`.
- **Validate an archive**, not only a source directory:
  `cloacinactl package validate data-pipeline-0.1.0.cloacina`.
- **Python packages** also go through the compiler. The compiler makes their metadata document,
  and installs their locked dependencies when the package has a `requirements.lock`.
  Make one with `cloacinactl package new <name>`. Python is the default `--lang`.

## Next Steps

You wrote a Rust workflow package from the standard scaffold.
You sent it through upload, compile, reconcile and execution.

Next: [04 — Packaging a Computation Graph](../04-packaging/)

## Related Resources

- [Creating Your First Package](../../../how-to/service/creating-your-first-package/): the how-to version of these steps
- [Use cloacina-compiler Locally](../../../how-to/service/use-cloacina-compiler-locally/)
- [Explanation: Packaged Workflow Architecture](../../../explanation/engine/packaged-workflow-architecture/)
- [CLI Reference](../../../reference/cli/)
