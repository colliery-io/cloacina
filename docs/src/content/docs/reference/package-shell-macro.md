---
title: "`cloacina_workflow_plugin::package!()` Macro"
description: "Reference for the cloacina_workflow_plugin::package!() unified plugin shell macro: where to put it, what it emits, ABI versioning."
sidebar:
  order: 30
  label: "package! Macro Reference"
---

`cloacina_workflow_plugin::package!()` is a one-line macro. It makes a Rust
crate into a full Cloacina plugin (a `.cloacina` package). The crate `cloacina-workflow-plugin` exports the macro
with `#[macro_export]`. Thus you must call it by that path:
`cloacina::package!()` does not resolve.

## Where to put it

Put the macro at the **crate root**, with no `cfg` gate:

```rust
// src/lib.rs

mod tasks;
mod triggers;
mod graphs;

cloacina_workflow_plugin::package!();
```

You do **not** add Cargo settings for it. You need no `[lib] crate-type`, no
`packaged` Cargo feature, no direct `cloacina-macros` dependency, and no
`build.rs`. When the compiler builds the package, it adds the `cdylib` and
`rlib` crate types and the `packaged` feature. The compiler does not change a
value that you set. The macro puts its expansion behind the `packaged`
feature. The shell also gives the runtime dependencies that it needs
(`async-trait`, `chrono`, computation-graph types), so you do not add them.

For the crates that need a `build.rs`, see
[`cloacina-build` and `build.rs`](../cloacina-build/).

Refer to the [migration guide](../../how-to/service/migrating-to-service-mode/)
for the minimal package shell in context.

## What it emits

In a `pub mod _ffi`, the macro emits a `CloacinaPackagePlugin` struct, its
implementation of the twelve methods of the
[FFI vtable](../ffi-vtable/), and a `fidius_plugin_registry!` registration.
Each method reads the inventory of the cdylib and converts the entries into
the wire types.

## Duplicate-invocation guard

If you call `cloacina_workflow_plugin::package!()` two times in one crate,
the crate does not compile. The macro emits a marker module,
`__cloacina_package_marker`, and a second call defines that module again.

## Interface version mismatch

The current interface version is **10**. Before the first method call, the
loader compares the interface version of the library with the version of
the host build. If they differ, the loader refuses the library with an error
that starts with `plugin interface mismatch` and names the two versions.
Thus a package that you built against an older `cloacina-workflow-plugin`
does not load on a newer host. Build the package again against the crates of
the release. The [FFI vtable reference](../ffi-vtable/#version-history) gives
the version history.

## Related

- [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/): why the shell reads the inventory of the cdylib, not of the host.
