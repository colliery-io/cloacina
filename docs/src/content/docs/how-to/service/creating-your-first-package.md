---
title: "Creating Your First Package"
description: "Scaffold, validate, pack, and upload a .cloacina package with cloacinactl package new"
sidebar:
  order: 15
---

`cloacinactl package new` writes a `.cloacina` source tree that the server
accepts. You do not write `package.toml` and the directory layout by hand.
This guide shows the full sequence: **new → validate → pack → upload**.

## Prerequisites

- `cloacinactl` on your `PATH`.
- For the upload step: a server profile. See
  [Deploying the API Server](../deploying-the-api-server/).
- For Rust packages: a Rust toolchain. Python packages need nothing more.

## Step 1: Scaffold

```bash
cloacinactl package new data-pipeline --lang python
```

`--lang` is `python` (the default) or `rust`. `--kind` sets the package shape:

| `--kind` | Python | Rust | Scaffolds |
|----------|--------|------|-----------|
| `workflow` (default) | ✅ | ✅ | tasks (`@cloaca.task` / `#[task]`) |
| `graph` | ✅ | ✅ | a computation graph (reactor, accumulator and nodes) |
| `cron` | ✅ | ✅ | a workflow that a cron trigger fires (`@cloaca.trigger(on, cron)` / `#[trigger(on, cron)]`) |

> A Python cron package has one task (`beat`). It also has a
> `@cloaca.trigger(on="<module>", cron="* * * * *")` declaration in
> `workflow/<module>/tasks.py`. The cron scheduler fires the `on` workflow on
> the schedule. It does not run the body of the trigger function. A Python
> `workflow` package can also use **poll** triggers
> (`@cloaca.trigger(name=…, poll_interval=…)`).

The command writes the package to `./<name>/`. To use a different directory,
add `--path <dir>`. The directory must be empty or must not exist. The module
and workflow name is the package name with each hyphen changed to an
underscore (`data-pipeline` → module `data_pipeline`).

The result for a Python workflow:

```
data-pipeline/
├── package.toml
└── workflow/
    └── data_pipeline/
        ├── __init__.py
        └── tasks.py        # bare @cloaca.task decorators
```

Edit the tasks or nodes to do your work. A Python package module uses **bare
decorators**. The loader gives the workflow its name from `workflow_name` or
`graph_name`. Do not put the tasks in a `WorkflowBuilder`. See
[Packaging Python Workflows](../../embed/packaging-python-workflows/).

## Step 2: Validate

`package validate` does the checks that the server does on upload. It also
finds some common author errors. It accepts a source directory **or** a packed
archive:

```bash
cloacinactl package validate data-pipeline
```

Before the upload, it finds these errors:

- unknown or refused `[metadata]` keys (`package_type`, `[[metadata.triggers]]`);
- a Python module tree that is not under `workflow/`, or an `entry_module` that does not resolve;
- a Python `requires_python` or vendored dependencies that do not match the Python version of `--python-version`;
- Python dependencies that do not ship as a lock file or in `vendor/`;
- a missing Rust `Cargo.toml` or `src/lib.rs`;
- an `__WORKSPACE__` placeholder in `Cargo.toml`;
- a computation graph package with no `graph_name`;
- a cron trigger in `#[workflow(triggers = [...])]` (a cron trigger binds
  with `on`).

## Step 3: Pack

```bash
cloacinactl package pack data-pipeline --out data-pipeline-0.1.0.cloacina
```

`pack` does the validation again and then writes the `.cloacina` archive
(tar, bzip2). With no `--out`, it writes `<dir>/<name>.cloacina`.

:::note
The output flag is `--out`. `-o` is the global flag for the output format.
:::

For a Rust package, you can run `cloacinactl package build data-pipeline` to
compile it on your machine first. This step is optional: the compiler builds
the package after the upload.

## Step 4: Upload

```bash
cloacinactl --tenant my_tenant package upload data-pipeline-0.1.0.cloacina
```

The server stores the package. A running `cloacina-compiler` then builds it,
and the server registers it. `cloacinactl package publish data-pipeline` does
the build, the pack and the upload in one command.

## See Also

- [Packaging Python Workflows](../../embed/packaging-python-workflows/): the Python format in detail
- [Package Format](../../../explanation/engine/package-format/): the archive layout and the `package.toml` schema
