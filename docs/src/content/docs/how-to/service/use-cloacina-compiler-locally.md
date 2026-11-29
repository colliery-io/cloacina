---
title: "How to Use `cloacina-compiler` Locally"
description: "Build, validate, and pack .cloacina packages without running the compiler service."
sidebar:
  order: 27
  label: "Use cloacina-compiler Locally"
---

This page tells you how to check, validate and pack `.cloacina` archives on
your computer or in continuous integration (CI) with the `cloacinactl
package` commands. You do not run the `cloacina-compiler` service for these
steps. Use them to find errors in a workflow before you publish it.

> **The key fact:** a `.cloacina` archive is a **source** archive (tar and
> bzip2). The `cloacina-compiler` service compiles the shared library after
> the upload. Nothing that you compile locally goes into the archive. A local
> `package build` of a Rust package is only a check that finds compile errors
> early.

## Prerequisites

- For Rust packages: a stable Rust toolchain.
- For Python packages: `uv` on `PATH` (or set `CLOACINA_UV` to the `uv`
  program).
- `cloacinactl` on your `PATH`.
- A package source tree in the canonical shape. To make one, use
  `cloacinactl package new` (see
  [Creating Your First Package](../creating-your-first-package/)).
  A Rust package needs **no** `[lib] crate-type`, no `packaged` feature and no
  `build.rs`: the compiler adds the build wiring.

## The local loop

Do these steps in the package folder:

1. Build the package. This step finds errors before the upload.

   ```bash
   cloacinactl package build .
   ```

2. Validate the source tree against the canonical package format:

   ```bash
   cloacinactl package validate .
   ```

3. Pack the source and the manifest into a `.cloacina` archive:

   ```bash
   cloacinactl package pack .
   ```

`package validate` also accepts a packed archive
(`cloacinactl package validate ./my-workflow.cloacina`). Use it to check the
archive that you upload.

## Step 1: `package build`

```text
cloacinactl package build <DIR> [--release]
```

- **Rust package:** the command runs `cargo build` in `<DIR>`. `--release`
  builds the release profile; the default is debug.
- **Python package** (`language = "python"` in `package.toml`): there is
  nothing to compile. The command locks the dependencies of `pyproject.toml`
  into `requirements.lock` with `uv`. With `--vendor` it also installs them
  into `vendor/<platform>/`, so the package carries them. With `--locked` it
  uses the `requirements.lock` of the package as it is. With `--no-lock` it
  reads no `pyproject.toml` and changes nothing.

The compiler service does the real build. For a Rust package, a local build
is optional: it shows compile errors on your computer, not in the build queue
of the server. For a Python package, the compiler vendors only what
`requirements.lock` names, so make the lock file before you publish.

**Common failures:**

- No `package.toml`: the command stops before it starts `cargo`.
- The dependencies name `cloacina` (the full crate), not the packaged pair
  (`cloacina-workflow` and `cloacina-workflow-plugin`). The build is then slow
  and the library is large. See [Migrating to Service Mode](../migrating-to-service-mode/).

## Step 2: `package validate`

```text
cloacinactl package validate <DIR | ARCHIVE> [--python-version <MAJOR.MINOR>]
```

The command checks the source tree or the archive against the canonical
package format. It uploads nothing. It checks the manifest schema, the layout
of the Python `workflow/` module and common errors. It refuses legacy keys
(`package_type`, `[[metadata.triggers]]`). For a Python package,
`--python-version` is the Python of the agents. The command checks
`requires_python` and the vendored dependencies against it.

## Step 3: `package pack`

```text
cloacinactl package pack <DIR> [--out <PATH>] [--sign <KEY_FILE>]
```

The command validates the source tree, then packs it into a `.cloacina`
archive (tar and bzip2, with the manifest in its full form). It leaves out
`target`, `.git`, `node_modules`, `__pycache__` and earlier `.cloacina`
archives.

```bash
# Default output: <DIR>/<name>.cloacina
cloacinactl package pack .

# Another output path
cloacinactl package pack . --out /tmp/my-workflow-1.0.0.cloacina
```

`--sign <KEY_FILE>` signs the archive and writes the signature next to it, as
`<archive>.sig`. The key file is an unencrypted Ed25519 private key in PKCS#8
PEM (`openssl genpkey -algorithm ed25519`) that only its owner can read. The
key stays on your computer. `package upload` sends `<archive>.sig` with the
archive when the file is there. See
[Package Signing](../security/package-signing/).

You upload the packed archive to the server (`package upload`), or put it in
the watch folder of a daemon.

## Publish in one command: `package publish`

To build, pack and upload in one command:

```bash
cloacinactl package publish . \
    --release \
    --tenant acme \
    --server https://cloacina.example.com \
    --api-key env:CLOACINA_API_KEY
```

The command does `package build`, `package pack` and `package upload` in that
order. `--sign <KEY_FILE>` signs the archive and sends the signature with the
upload. The uploaded package runs only after a `cloacina-compiler` service
completes its build (see below).

## When you need `cloacina-compiler`

The compiler service is necessary to **run** a package. An uploaded package,
Rust or Python, stays at `build_status = pending` until a `cloacina-compiler`
process on the same database claims it and completes the build. For a Python
package the compiler vendors the dependencies of `requirements.lock` and
reads the metadata of the package. The local loop above is optional.

Run the service, locally or in your deployment, when:

- You want an uploaded package to load and run.
- Many authors publish packages, and you want builds in one place that give
  the same result each time.
- You want to apply a build policy (vendored dependencies, resource limits,
  time limits).

To start the service locally:

```bash
cloacinactl compiler start --database-url "$DATABASE_URL"
```

For the service in production (threat model, vendored crates, resource limits,
audit events), see [Run cloacina-compiler in Production](../running-the-compiler/).

## Related

- [Creating Your First Package](../creating-your-first-package/): make, validate, pack and upload a package.
- [Migrating to Service Mode](../migrating-to-service-mode/): change an embedded workflow crate into the packaged shape.
- [`package!()` Macro Reference](../../../reference/package-shell-macro/): what the compiled plugin exports.
- [The reconciler](../../../explanation/service/reconciler-pipeline/): what happens when the server loads a package.
- [CLI Reference](../../../reference/cli/): all flags of `cloacinactl package`.
- [Compiler Deployment Runbook](../compiler-deployment-runbook/): run `cloacina-compiler` as a service.
