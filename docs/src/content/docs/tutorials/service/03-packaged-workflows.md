---
title: "03 — Packaged Workflows"
description: "Make workflow packages that you can distribute, with the packaged workflow system"
sidebar:
  order: 13
---

In this tutorial, you write a Rust workflow package from the standard scaffold.
Then you pack it, upload it, and execute it.

## Prerequisites

- You completed [01 — Deploy a Server](../01-deploy-a-server/).
  You need the server, the compiler, the `acme` tenant and the profile from that tutorial.
- You know Rust and Cargo projects.
- The `cloacinactl`, `cloacina-server` and `cloacina-compiler` binaries on your `PATH`.

A `.cloacina` package is a source archive. The compiler builds it after the upload. See
[Packages and the FFI Boundary](../../../explanation/engine/packaging/).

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

[features]
default = ["packaged"]
packaged = []

[dependencies]
cloacina-workflow = { version = "0.15", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.15"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

:::caution[The compiler adds the build settings]
The file has **no** `[lib] crate-type`, no `build.rs` and no build-dependencies.
At build time, the `cloacina-compiler` service adds `crate-type = ["cdylib", "rlib"]`, and the `packaged` feature if the file does not have it.
The `[features]` table lets a local `cargo test` compile the package. See [Test a packaged Rust crate](../../../how-to/embed/testing-workflows/#test-a-packaged-rust-crate).
A package has only the dependencies above and your workflow source.
For the crates that need a `build.rs`, see [`cloacina-build` and `build.rs`](../../../reference/cloacina-build/).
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

The workflow and task definitions are the **same** as in the embedded form. The one addition is
**`cloacina_workflow_plugin::package!();`** at the crate root. This macro makes the FFI
(foreign function interface) vtable that a server uses to load the compiled library.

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

To find errors before the upload, you can build the package locally:

```bash
cloacinactl package build data-pipeline
```

## Step 4: Validate and pack

```bash
cloacinactl package validate data-pipeline
cloacinactl package pack data-pipeline
# data-pipeline-0.1.0.cloacina
```

`validate` examines the source tree, and does not upload. `pack` makes the archive in the current directory.

## Step 5: Upload and let the compiler build

If no compiler runs, an uploaded package stays at `build_status = pending`.
Make sure that the compiler from tutorial 01 runs. Then upload the package:

```bash
cloacinactl package upload data-pipeline-0.1.0.cloacina --tenant acme
```

The command prints the package ID. A line that starts with
`warning: the runs of this package are held to priority 5 or lower` is the
[priority limit](../../../explanation/priority/#the-limit-of-a-publisher-and-of-a-creator) of your key, not an error.

If the build fails, correct the source and raise the version in
`package.toml` and in `Cargo.toml`. Then pack and upload again. The server
refuses a second upload of a version whose build failed.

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

- `cloacinactl package publish data-pipeline` does build, pack and upload in one command.
- `package validate` also takes an archive: `cloacinactl package validate data-pipeline-0.1.0.cloacina`.
- Python packages also go through the compiler. It installs their locked dependencies when the package has a `requirements.lock`.

## Next Steps

- Next: [04 — Packaging a Computation Graph](../04-packaging/)
- [Use cloacina-compiler Locally](../../../how-to/service/creating-your-first-package/)
