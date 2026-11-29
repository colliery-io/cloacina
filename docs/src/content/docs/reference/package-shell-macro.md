---
title: "`cloacina_workflow_plugin::package!()` Macro"
description: "Reference for the cloacina_workflow_plugin::package!() unified plugin shell macro: where to put it, what it emits, ABI versioning."
sidebar:
  order: 30
  label: "package! Macro Reference"
---

`cloacina_workflow_plugin::package!()` is a one-line macro. It makes a Rust crate into a full Cloacina plugin (a `.cloacina` package). It replaces the old `_ffi` code that each macro made. You do not write the foreign function interface (FFI) vtable, the `inventory` walk, or the trait implementation. The crate `cloacina-workflow-plugin` exports the macro with `#[macro_export]`. Thus you must call it by that path: `cloacina::package!()` does not resolve.

## Where to put it

Put the macro at the **crate root**, with no `cfg` gate:

```rust
// src/lib.rs

mod tasks;
mod triggers;
mod graphs;

cloacina_workflow_plugin::package!();
```

You do **not** add Cargo settings for it. You need no `[lib] crate-type`, no `packaged` Cargo feature, no direct `cloacina-macros` dependency, and no `build.rs`. When the compiler builds the package, it adds the `cdylib` and `rlib` crate types and the `packaged` feature. The compiler does not change a value that you set. The macro puts its expansion behind the `packaged` feature. The shell also gives the runtime dependencies that it needs (`async-trait`, `chrono`, computation-graph types), so you do not add them.

Refer to the [migration guide](../../how-to/service/migrating-to-service-mode/) for the minimal package shell in context.

## What it emits

The macro emits these items in a `pub mod _ffi`, gated on `#[cfg(feature = "packaged")]`:

- A `CloacinaPackagePlugin` struct.
- An `impl cloacina_workflow_plugin::CloacinaPlugin for
  CloacinaPackagePlugin` block with all eleven FFI vtable methods (indices
  0 to 10). Each method reads the local inventory of the cdylib:
  `inventory::iter::<TaskEntry>`, `<WorkflowDescriptorEntry>`,
  `<ComputationGraphEntry>`, `<AccumulatorEntry>`, `<ReactorEntry>`,
  `<TriggerEntry>`, `<TriggerlessGraphEntry>` or `<ConstructorEntry>`.
  It converts the matching entries into the wire types.
- A `fidius_plugin_registry!` registration, so that the host can find
  the plugin at load time.

The host calls each method by its **positional index** (refer to the [FFI Vtable Reference](../ffi-vtable/)). The macro adds no layer between the host and the inventory entries. It only converts the entries across the FFI boundary.

## Duplicate-invocation guard

If you call `cloacina_workflow_plugin::package!()` two times in one crate, the crate does not compile. The macro emits a marker module, `__cloacina_package_marker`. A second call defines that module again, and the compiler stops with an error. Thus a crate cannot have two `CloacinaPackagePlugin` implementations.

## Why a single shell macro

The shell puts all FFI code in one expansion site. That site always matches the `CloacinaPlugin` trait declaration. For the design reasons, the model that this replaced, and the trade-offs, refer to [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/).

## Inventory boundary

The shell macro reads the inventory section of the cdylib, not the inventory of the host. The FFI vtable connects the two sides of the shared-library boundary. Refer to [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/) for the full mechanism.

## Versioning

The `CloacinaPlugin` trait has a version. The current interface version is **8** (`#[fidius::plugin_interface(version = 8, buffer = PluginAllocated)]`).

Before the first method call, the workflow loaders of Cloacina compare the interface version of the library with the version of the host build. If the two numbers are different, the loader refuses the library. The error starts with `plugin interface mismatch` and names the two versions. Thus a package that you built against an older `cloacina-workflow-plugin` does not load on a newer host. Build the package again against the crates of the release.

The bincode wire layout is positional. Thus each version change since version 4 adds fields to a wire type:

| Change | Reason |
|---|---|
| 4 to 5 | `TaskExecutionRequest` gets `resolved_secrets`. |
| 5 to 6 | `TaskExecutionRequest` gets `task_execution_id`, so a packaged task can name itself when it calls the host to defer. |
| 6 to 7 | `TaskMetadataEntry` gets `requires_handle`. |
| 7 to 8 | `TriggerPackageMetadata` gets `timezone`. |

The trait marks methods 4 to 8 `#[optional(since = 2)]`, method 9 (`get_input_interface`) `#[optional(since = 3)]`, and method 10 (`get_constructor_metadata`) `#[optional(since = 4)]`. If a method returns `CallError::NotImplemented`, the host reads this as "the package declares none of these items".

The compiler records the interface version on each Rust package that it builds. An agent reports its version when it registers. The server sends a package only to an agent with the same version.

## Host interfaces

The plugin can also call the host. Two host interfaces have their own versions. fidius binds each one by name at load time:

- `CloacinaHost` (version 1): `release_slot`, `reclaim_slot` and `set_sub_status`, for `handle.defer_until(..)` in a packaged task.
- `CloacinaLog` (in `host_log`, version 1): the host writes the log lines of the package with its own subscriber.

A plugin that does not use a host interface does not import it.

## Related

- [FFI Vtable Reference](../ffi-vtable/): the full specification of each method.
- [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/): why the cdylib boundary is important.
- [Reconciler Pipeline](../../explanation/service/reconciler-pipeline/): how the host uses what `package!()` emits.
- [Migrating to Service Mode](../../how-to/service/migrating-to-service-mode/): the minimal package shell in context.
