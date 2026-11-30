---
title: "Trigger-less Computation Graphs"
description: "Computation graphs that a workflow task calls, with no reactor, no accumulators and no input cache"
sidebar:
  order: 26
---

A **trigger-less graph** is a `#[computation_graph]` with no `trigger`: no
reactor, no accumulators and no input cache. A workflow task calls it with
`invokes = computation_graph("name")` and the task context as input; the graph
runs to completion and writes the output of each terminal node into the context
under that node's name. For the declaration, see
[Computation graph in a workflow task](../../../how-to/computation-graphs/computation-graph-in-workflow/).

Use one when the work has the shape of a graph (parallel nodes, routing,
terminal outputs) but a workflow decides when it runs. Use a graph bound to a
reactor when it must fire on each new input, when several subscribers share one
reactor, or when it ends a continuous stream. One package can declare both.

## The same binary

The task finds the graph by name in the inventory of its own binary, so the
graph must be built into the same binary as the task: the same application, or
the same package cdylib. A name that is not found, or that names a graph bound
to a reactor, fails the task with
`computation_graph '<name>' is not registered as a trigger-less graph in this
runtime`.

## Why FFI methods 7 and 8

The host also registers each trigger-less graph of a package in its `Runtime`.
A cdylib's inventory is not visible to the host (see
[Macros and runtime seeding](../inventory-and-runtime-seeding/)), so the
reconciler uses two FFI methods:

- **Method 7** (`get_triggerless_graph_metadata`) gives the names of the graphs
  and of their terminal nodes; the reconciler builds one
  `TriggerlessGraphRegistration` per graph.
- **Method 8** (`invoke_triggerless_graph`) runs a graph inside the cdylib, on
  the cdylib's own Tokio runtime, and returns the terminal outputs as JSON. The
  host never drives a future across the FFI boundary.

Trigger-less graphs load in step 4 of the
[reconciler pipeline](../../service/reconciler-pipeline/). Unload only drops the
registration: a trigger-less graph has no running task to stop.

## Errors

A graph that fails gives `GraphResult::Error`; the task fails with
`computation_graph '<name>' invocation failed: ...`, `on_failure` runs, and the
retry policy of the task applies. The host adapter of method 8 adds two
messages: `Graph '<name>' returned !success without an error message` (the
panic details are in the plugin's log), and
`FFI invoke_triggerless_graph for '<name>' failed: ...`, an infrastructure fault
fixed by a reload of the package.
