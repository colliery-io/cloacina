---
title: "Macros and Runtime Seeding"
description: "What the macros check at compile time, how their output reaches the Runtime registries through inventory, and why inventory stops at a shared-library boundary"
sidebar:
  order: 20
---

The macros (`#[task]`, `#[workflow]`, `#[trigger]`, `#[reactor]`,
`#[computation_graph]` and the accumulator macros) check the declarations at compile
time and register each one so the runtime can find it with no call from you.

## What the macros check at compile time

`#[workflow]` goes on a `pub mod` that holds `#[task]` functions. The
[compile-time checks](../../../reference/macros/#compile-time-validation) catch
missing dependencies (with a "Did you mean" hint) and cycles. A second task
with the same id in one crate is a compile error that names both files.
`#[task]` also hashes the function signature and body into the code
fingerprint of the [workflow version](../workflow-versioning/).

These checks are best effort: the macro registry is behind a lock, and when
the lock is busy (macros run in parallel) the check is skipped. The dependency
and cycle checks are also skipped in a crate whose name contains `test` or is
`cloacina`. The workflow is validated again when its constructor runs (it
panics with `Workflow validation failed`), so a skipped check is still made
before a run.

A procedural macro emits paths that are resolved in your crate, not in the macro
crate. The generated code reaches `async-trait` and `chrono` through
`cloacina_workflow::__private`, so you do not add them. It names `serde_json`
directly, so `serde_json` must be a dependency of your crate.

## How registration works: `inventory`

Each macro emits, next to the generated type, an `inventory::submit!` block
with a **constructor entry** (for a task, a `TaskEntry` with its namespace and
a constructor closure). The [`inventory`](https://docs.rs/inventory) crate
collects these entries in a linker section of the binary, and
`inventory::iter` walks them.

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

For embedded code that is the whole program. For a package (a `.cloacina`
cdylib) it is a hard wall: the package's `submit!` blocks fill the package's
section, and the host's `seed_from_inventory()` finds none of them. This is how
the C linker works, not a fault in `inventory`.

The FFI interface crosses the wall. The [`package!()`](../../../reference/package-shell-macro/)
shell implements `CloacinaPlugin` inside the cdylib, where the package's own
inventory is visible; each metadata method walks it and returns wire types. The
host calls those methods at load and registers one constructor per task,
reactor, trigger and graph (see the [FFI vtable](../../../reference/ffi-vtable/)).
The `Runtime` ends up with the same kind of constructors either way, and
lookups do not care which.

So `cloacina::package!()` must be at the crate root of a package and the
`packaged` feature must be on; without them the cdylib has no FFI interface and
the host cannot find your tasks.

## See also

- [Macro reference](../../../reference/macros/) · [Reconciler pipeline](../../service/reconciler-pipeline/)
