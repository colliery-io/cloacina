---
title: "Package Manifest Reference"
description: "The package.toml manifest — moved to the Package Format reference"
sidebar:
  order: 45
  label: "Package Manifest"
---

:::caution[Moved: `manifest.json` is removed]
Packages do **not use** the old `manifest.json` schema that this page described.
A package has a top-level **`package.toml`** file: a `[package]` table for the identity and
a closed `[metadata]` table. The server reads `package.toml` directly.
:::

The manifest schema is now with the archive format:

- **[Package Format](../../explanation/engine/package-format/)**: the layout of the
  `.cloacina` archive (Rust and Python) and the full schema of the `[package]` and
  `[metadata]` tables of `package.toml`. It also lists the keys that the
  closed `[metadata]` table rejects (`package_type`, `[[metadata.triggers]]`).
- **[Packaging Python Workflows](../../how-to/embed/packaging-python-workflows/)**:
  the procedure to package a Python workflow.

## Triggers

The manifest does **not** declare triggers. The code declares them, with
`#[trigger]` (Rust) or `@cloaca.trigger` (Python). Cloacina reads them from the
package code when it loads the package. Refer to
[Packaged Triggers](../../tutorials/embed/14-packaged-triggers/).

## Declared params and task docs

`package.toml` does not hold these facts. The compiler reads them from the code of
the package and stores them in the metadata document of the package
(`workflow_packages.metadata_document`):

- **`declared_params`**: the JSON Schema input slots from
  `#[workflow(params(...))]` or `@cloaca.workflow_params(...)`. These are the
  typed inputs of the workflow at execute time. The web UI shows a typed
  run form from them, and the execute API validates the context against them. Refer to
  [Declared params](../macros/#declared-params).
- **Task `what` and `why` docs**: the structured task documentation from the
  `#[task]` doc comments or the `@task` docstrings (the `what:` and `why:`
  convention). Each `WorkflowTaskNode` of the API gives them as `doc_what` and
  `doc_why`.
