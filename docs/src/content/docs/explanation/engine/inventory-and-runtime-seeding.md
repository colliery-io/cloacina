---
title: "Macros and Runtime Seeding"
description: "What the macros check at compile time, how their output reaches the Runtime registries through inventory, and why inventory stops at a shared-library boundary"
sidebar:
  order: 20
---

The macros (`#[task]`, `#[workflow]`, `#[trigger]`, `#[reactor]`,
`#[computation_graph]` and the accumulator macros) do two things. They check the
declarations at compile time, and they register each declaration so the runtime
can find it with no call from you. This page explains both, and why registration
works differently for a package.

## What the macros check at compile time

`#[workflow]` goes on a `pub mod` that holds `#[task]` functions. (There is no
function-like `workflow!` macro.) When the crate compiles:

- `#[task]` records the task id (the function name when no `id` is given), its
  dependencies and its source file in a registry inside the macro crate. A second
  task with the same id in the same crate is a compile error that names both
  files.
- `#[workflow]` checks that each dependency names a task, and suggests close
  names for a typo ("Did you mean: ...?"). It runs a depth-first search for
  cycles and reports the cycle path.
- `#[task]` hashes the function signature and body into a code fingerprint,
  used for the [workflow version](../workflow-versioning/).

These checks are best effort. The macro registry lives in the compiler process
and is behind a lock; when the lock is busy (macros run in parallel), the check
is skipped and the build goes on. The dependency and cycle checks are also
skipped in a crate whose name contains `test` or is `cloacina`, where tasks can
be spread across modules. The workflow is validated again when its constructor
runs: missing tasks and cycles fail there (the generated constructor panics with
`Workflow validation failed`), so a check that the macro skipped is still made
before a run.

A procedural macro emits paths that are resolved in your crate, not in the macro
crate. The generated code reaches `async-trait` and `chrono` through
`cloacina_workflow::__private`, so you do not add them. It names `serde_json`
directly, so `serde_json` must be a dependency of your crate.

## How registration works: `inventory`

Each macro emits, next to the generated type, an `inventory::submit!` block with
a **constructor entry**:

```rust
cloacina_workflow_plugin::inventory::submit! {
    cloacina_workflow_plugin::TaskEntry {
        namespace: || cloacina::TaskNamespace::new(
            "public", "embedded", "my_workflow", "my_task",
        ),
        constructor: || std::sync::Arc::new(MyTask::new()),
    }
}
```

The [`inventory`](https://docs.rs/inventory) crate collects these entries in a
linker section of the binary. `inventory::iter::<TaskEntry>()` walks them.

A `Runtime` holds registries of constructors (closures that make a fresh value
when work runs), not instances. `Runtime::new()` calls `seed_from_inventory()`,
which walks seven entry types and registers each one: tasks (by
`TaskNamespace`), workflows, triggers, computation graphs, trigger-less graphs,
reactors (by name) and stream backends (by type name). After that the runtime
knows every embedded declaration of the binary.

## Why registries live on a `Runtime`

The registries belong to a `Runtime` value, not to the process:

- **Nothing runs before `main`.** Registration is a list in a linker section,
  read after start, so it can use Tokio, logging and the allocator like any other
  code.
- **Two packages cannot overwrite each other.** Each `Runtime` has its own
  registries, scoped by tenant. A name that one package holds is refused to
  another package, not silently replaced.
- **Tests can start empty.** `Runtime::empty()` makes a runtime with no entries;
  a test registers exactly what it needs.

## The shared-library boundary

`inventory` writes to a linker section, and **each shared library has its own
section**. `inventory::iter` walks only the section of the binary that calls it.

For embedded code that is the whole program: the macros and the iterator are in
one binary.

For a package (a `.cloacina` cdylib) it is a hard wall. The package's `submit!`
blocks fill the package's section. The host's `seed_from_inventory()` walks the
host's section and finds none of them. This is how the C linker works, not a
fault in `inventory`.

The FFI interface crosses the wall. The [`package!()`](../../../reference/package-shell-macro/)
shell implements `CloacinaPlugin` inside the cdylib, where the package's own
inventory is visible; each metadata method walks it and returns wire types. The
host calls those methods at load:

- Method 0 (`get_task_metadata`): the host registers one `DynamicLibraryTask`
  constructor per task.
- Method 4 (`get_reactor_metadata`): the host registers one reactor constructor
  per reactor.
- The other metadata methods do the same for triggers, graphs and trigger-less
  graphs.

The `Runtime` ends up with the same kind of constructors either way: embedded
ones from the host's inventory, packaged ones from the FFI methods. Lookups do
not care which.

## When this matters

- **Writing a package.** `cloacina::package!()` must be at the crate root and
  the `packaged` feature must be on; without them the cdylib has no FFI
  interface and the host cannot find your tasks.
- **A task is missing.** In embedded code, check that the runtime was seeded
  (`Runtime::new()` seeds; `Runtime::empty()` does not). In a package, check what
  `get_task_metadata()` returns.
- **Tests of registration.** Use `Runtime::empty()` and `register_*` calls for
  isolation, or `Runtime::new()` to start from the inventory.

## See also

- [`package!()` reference](../../../reference/package-shell-macro/)
- [Macro reference](../../../reference/macros/)
- [FFI vtable reference](../../../reference/ffi-vtable/)
- [Reconciler pipeline](../../service/reconciler-pipeline/): what the host does
  with the FFI metadata.
