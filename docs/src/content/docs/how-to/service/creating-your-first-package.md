---
title: "Creating Your First Package"
description: "Scaffold, validate, pack, and upload a .cloacina package with cloacinactl package new"
sidebar:
  order: 15
---

`cloacinactl package new` writes a `.cloacina` source tree that the server
accepts. This guide shows the full sequence: **new → build → validate → pack →
upload**. You can do all steps on your computer or in continuous integration
(CI). For all flags, see the
[cloacinactl flag reference](../../../reference/cloacinactl-flags/).

A `.cloacina` archive is a **source** archive (tar and bzip2). After the
upload, a `cloacina-compiler` service on the same database builds it. Until
then the package stays `pending`, for Rust and for Python. Nothing that you
compile locally goes into the archive.

## Prerequisites

- `cloacinactl` on your `PATH`.
- For the upload step: a server profile. See
  [Deploying the API Server](../deploying-the-api-server/).
- For Rust packages: a Rust toolchain.
- For Python packages with dependencies in `pyproject.toml`: `uv` on `PATH`,
  or `CLOACINA_UV` set to the `uv` program. `package build` runs it.

## Step 1: Scaffold

```bash
cloacinactl package new data-pipeline --lang python
```

`--lang` is `python` (the default) or `rust`. `--kind` sets the package shape:

| `--kind` | Scaffolds |
|----------|-----------|
| `workflow` (default) | tasks (`@cloaca.task` / `#[task]`) |
| `graph` | a computation graph (reactor, accumulator and nodes) |
| `cron` | a workflow that a cron trigger fires (`@cloaca.trigger(on, cron)` / `#[trigger(on, cron)]`) |

The cron scheduler fires the `on` workflow on the schedule. It does not run
the body of the trigger function. A Python `workflow` package can also use
**poll** triggers (`@cloaca.trigger(name=…, poll_interval=…)`).

### A cron trigger in a package

The trigger goes in the source of the package, beside its workflow. `on` names
the workflow. `cron` has five fields, or six with the seconds first.
`timezone` is an IANA name, and the default is UTC.

Rust, `src/lib.rs` (`cloacinactl package new load-orders --lang rust --kind cron`):

```rust
use cloacina_workflow::{Context, TaskError, task, trigger, workflow};

cloacina_workflow_plugin::package!();

#[trigger(on = "load_orders", cron = "*/5 * * * *", timezone = "Europe/Paris")]
pub async fn load_orders_cron() {}

#[workflow(name = "load_orders")]
pub mod load_orders_wf {
    use super::*;

    #[task(id = "load", dependencies = [])]
    pub async fn load(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("loaded", serde_json::json!(true))?;
        Ok(())
    }
}
```

Python, `workflow/load_orders/tasks.py` (`cloacinactl package new load-orders --lang python --kind cron`):

```python
import cloaca


@cloaca.trigger(on="load_orders", cron="*/5 * * * *", timezone="Europe/Paris")
def load_orders_cron():
    pass


@cloaca.task(id="load", dependencies=[])
def load(context):
    context.set("loaded", True)
    return context
```

The schedule starts when the server loads the package. `cloacinactl trigger
list` shows it with its next run.

### The files

The command writes the package to `./<name>/`, or to `--path <dir>`. The
directory must be empty or must not exist. The module and workflow name is
the package name with each hyphen changed to an underscore (`data-pipeline` →
`data_pipeline`).

```
data-pipeline/
├── package.toml
└── workflow/
    └── data_pipeline/
        ├── __init__.py
        └── tasks.py        # bare @cloaca.task decorators
```

A Python package module uses **bare decorators**. Do not put the tasks in a
`WorkflowBuilder`. See
[Packaging Python Workflows](../../embed/packaging-python-workflows/). A Rust
package needs no `[lib] crate-type`, no `packaged` feature and no `build.rs`:
the compiler adds the build wiring. For the crates that need a `build.rs`,
see [`cloacina-build` and `build.rs`](../../../reference/cloacina-build/).

## Step 2: Build

```bash
cloacinactl package build data-pipeline
```

- **Rust package:** the command runs `cargo build` (`--release` for the
  release profile). This step is optional. It shows compile errors on your
  computer, not in the build queue of the server. If the dependencies name
  `cloacina` and not `cloacina-workflow` and `cloacina-workflow-plugin`, the
  build is slow: see [Migrating to Service Mode](../migrating-to-service-mode/).
- **Python package:** the command locks the dependencies of `pyproject.toml`
  into `requirements.lock`. The compiler vendors only what this file names,
  so make it before you publish. With `--vendor`, the command also installs
  the dependencies into `vendor/<platform>/`. With `--locked`, it uses the
  lock file as it is. With `--no-lock`, it changes nothing.

## Step 3: Validate

`package validate` does the checks that the server does on upload, and finds
common author errors. It accepts a source directory **or** a packed archive:

```bash
cloacinactl package validate data-pipeline
```

It finds these errors:

- unknown or refused `[metadata]` keys (`package_type`, `[[metadata.triggers]]`);
- a Python module tree that is not under `workflow/`, or an `entry_module` that does not resolve;
- a Python `requires_python` or vendored dependencies that do not match `--python-version` (the Python of the agents);
- Python dependencies that do not ship as a lock file or in `vendor/`;
- a missing Rust `Cargo.toml` or `src/lib.rs`, or an `__WORKSPACE__` placeholder in `Cargo.toml`;
- a path that leaves the package folder, for example `path = "../provider"` in `Cargo.toml`, or a key from a `[workspace]` above it (see [One folder](#one-folder));
- a package that is larger than the server unpacks;
- a computation graph package with no `graph_name`;
- a cron trigger in `#[workflow(triggers = [...])]` (a cron trigger binds
  with `on`).

It prints a warning for each graph of a Python package that does not run. See
[One graph in each package](../../embed/packaging-python-workflows/#one-graph-in-each-package).

## Step 4: Pack

```bash
cloacinactl package pack data-pipeline --out data-pipeline-0.1.0.cloacina
```

`pack` does the validation again, then writes the archive. With no `--out`,
it writes `<name>-<version>.cloacina` in the current directory. It leaves out `target`, `.git`,
`node_modules`, `__pycache__` and earlier `.cloacina` archives.

:::note
The output flag is `--out`. `-o` is the global flag for the output format.
:::

### One folder

A package is a source archive of one folder: the package folder. The server
builds the package from the archive only. Thus the package cannot name a file
outside its folder. `package validate`, `pack`, `build` and `publish` refuse
these, and the compiler refuses them too:

- In `Cargo.toml`, a relative path that leaves the folder: a path dependency,
  a `[patch]`, a member of `[workspace]`, `package.workspace`, `package.build` or
  `lib.path`. The rule is the same for each crate in the folder that the
  package uses by `path`.
- In `Cargo.toml`, a key with `workspace = true` when no `Cargo.toml` in the
  package folder has the `[workspace]`. Copy the value from that `[workspace]`
  into the package.
- In `package.toml`, a relative `path` in `[metadata.providers]`. The compiler
  does not resolve it from the package folder.

```text
Error: Cargo.toml: the dependency `provider` has the path "../provider", which is outside the package folder.
```

To use a crate that is not in the package folder, do one of these:

- Publish the crate, and use a version or a git dependency. For a crate of your
  repository, see
  [Use Crates of Your Repository in a Package](../use-crates-of-your-repository/).
- Move the crate into the package folder.
- Put a symbolic link to the crate in the package folder, and give the link
  as the `path`.

`pack` follows each symbolic link in the package folder, and the archive holds
a copy of the files. The size check counts the copy. A link that leaves the
folder gets a warning with its target. Read these warnings before you publish a
package from a different author: the copy goes to the server.

An absolute path names a folder on the machine of the compiler. The commands
cannot see that machine, so they give a warning. The compiler
refuses the path, if its operator did not allow the folder with
`--allow-local-path`. See
[Allow a local folder](../running-the-compiler/#6-allow-a-local-folder). A
`file:` URL is an absolute path too.

The same rules apply to the paths in `.cargo/config.toml` of the package.

`--sign <KEY_FILE>` signs the archive and writes `<archive>.sig` next to it.
See [Package Signing](../security/package-signing/).

### The source of the package

When the package folder is in a git checkout, `pack` writes
`[metadata] source` into the `package.toml` of the archive. The source has
the remote URL with no credentials, the commit of `HEAD` and the package
folder from the repository root. It has `dirty = true` when the working tree
has changes that are not in a commit. Rust and Python packages get it alike.
The archive's content hash and signature cover it.

```bash
git -C data-pipeline status --porcelain   # empty: the package is clean
cloacinactl package pack data-pipeline --out data-pipeline-0.1.0.cloacina
```

After the upload, `cloacinactl package versions data-pipeline` shows the
commit of each version in the `SOURCE` column, with `+dirty` for a dirty one.
The package detail and each execution (`GET
/v1/tenants/{tenant}/executions/{id}`, field `packages`) carry the whole
source.

`--no-source` packs with no source. Outside a git checkout `pack` writes
none. A server before 0.13 refuses a package with a source. A tenant with the
setting `refuse_dirty_packages` refuses a dirty package at upload with the code
`dirty_package`: commit the changes and pack again. A tenant admin sets it:

```bash
cloacinactl tenant settings set my_tenant --refuse-dirty-packages true
cloacinactl tenant settings get my_tenant
```

See [`[metadata] source`](../../../reference/package-manifest/#metadata-source).

## Step 5: Upload

```bash
cloacinactl --tenant my_tenant package upload data-pipeline-0.1.0.cloacina
```

`package upload` also sends `<archive>.sig` when the file is there. You can
also put the archive in the watch folder of a daemon.

The upload prints the package ID. With a key that is not an admin key, it
also prints this line on stderr:

```text
warning: the runs of this package are held to priority 5 or lower: 5 is the highest priority its publisher may set now. A workflow or task that declares a higher priority (a smaller number) runs at 5
```

The upload succeeded. The line tells the
[priority limit](../../../explanation/priority/#the-limit-of-a-publisher-and-of-a-creator) of the key. The role `write` has the limit 5. Work that sets no priority
also has priority 5. Thus a package that declares no priority runs the same
with or without the limit.

You can upload a version one time. When the build of a version fails, correct
the source, raise the version in `package.toml` (and in `Cargo.toml`), then
pack and upload again. The server refuses a second upload of a failed version
with `Package already exists`.

`cloacinactl package publish data-pipeline` does the build, the pack and the
upload in one command. It takes `--release`, `--sign`, `--no-source`,
`--tenant`, `--server` and `--api-key`, and records the source as `pack`
does.

## See Also

- [Run cloacina-compiler in Production](../running-the-compiler/): the compiler service
- [Package Format](../../../explanation/engine/package-format/): the archive layout and the `package.toml` schema
