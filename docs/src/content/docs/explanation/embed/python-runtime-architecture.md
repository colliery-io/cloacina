---
title: "Python Runtime Architecture"
description: "How the Python surface sits on the Rust runtime: the crate split, the PyO3 boundary, the GIL, and the two ways the cloaca module is made."
sidebar:
  order: 10
---

This page explains how the Python module `cloaca` sits on the Rust runtime,
and what that costs.

## A crate of its own

The Python bindings are the crate `cloacina-python`, apart from the core
crate `cloacina`. So `cloacina` has no PyO3 or maturin in its dependencies:
Python support is the wheel (`pip install cloaca`), not a feature flag of
the library. The wheel wraps `cloacina-python`, which depends on `cloacina`.
`cloaca.DefaultRunner`, `@cloaca.task`, `cloaca.WorkflowBuilder` and the rest
are PyO3 types over the same Rust types the Rust crate exposes.

## The PyO3 boundary

Every Python call crosses into Rust:

- **Scheduling runs in Rust, not in a Python event loop.** A Python task body
  is a plain `def` function. The runtime runs it on tokio's blocking-thread
  pool (`spawn_blocking`) and takes the GIL only for the Python call. There
  is no asyncio integration.
- **Context values cross as JSON.** The conversion happens at every task
  boundary, so large or binary state is expensive to pass through the
  context again and again.
- **The GIL is held while Python code runs.** The bindings release the GIL
  before they block on a Rust future, in one bridge
  (`crates/cloacina-python/src/gil.rs`). A Python task body holds the GIL for
  its whole run, so CPU-bound Python tasks do not run in parallel on threads
  the way Rust tasks do.

## One authoring surface, two ways it is made

The `cloaca` module is made in two ways: as the pip wheel, and as a module
that a host binary (`cloacina-agent`, the compiler's describe step, or a
server that loads packages in its own process) puts into its embedded
interpreter before it imports a Python package.
Both call the same registration function (`register_authoring` in
`crates/cloacina-python/src/lib.rs`), so `@cloaca.task`, `@cloaca.trigger`,
`WorkflowBuilder` and the other authoring symbols are the same in both. The
wheel adds the host symbols that only a program that runs workflows itself
needs: `DefaultRunner`, `DefaultRunnerConfig`, `WorkflowResult` and the
PostgreSQL admin classes.

## Rust and Python track each other

The two surfaces cover the same features. A Rust feature that Python lacks
is a gap to close, not a design choice.

| Rust | Python |
|---|---|
| `#[task(...)]` | `@cloaca.task(...)` |
| `#[workflow(...)]` | `cloaca.WorkflowBuilder` context manager (in a package, `workflow_name` in `package.toml` names it) |
| `#[trigger(...)]` | `@cloaca.trigger(...)` |
| `#[reactor(...)]` | `@cloaca.reactor(...)` |
| `#[computation_graph(...)]` | `ComputationGraphBuilder` context manager |
| `DefaultRunner` | `cloaca.DefaultRunner` |

## See also

- [Architecture Overview](../../engine/architecture-overview/)
- [Macros and Runtime Seeding](../../engine/inventory-and-runtime-seeding/)
- [Python API Reference](../../../reference/python-api/)
