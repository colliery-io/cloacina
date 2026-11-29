---
title: "Trigger-less Computation Graphs"
description: "Computation graphs that a workflow task calls, with no reactor, no accumulators and no input cache"
sidebar:
  order: 26
---

Most computation graphs are driven by a
[reactor](../../../reference/glossary/#reactor): the reactor reads accumulators,
fires the graph when its criteria are met, and passes the input cache to the
entry nodes. A **trigger-less graph** has no reactor, no accumulators and no
input cache. A workflow task calls it with the task context as input; the graph
runs to completion and writes the outputs of its terminal nodes back into the
context.

## When to use one

Use a trigger-less graph when the work has the shape of a graph (parallel nodes,
routing, terminal outputs) but a workflow decides when it runs, and the
downstream tasks read its results as ordinary context keys.

Use a graph bound to a reactor when the graph must fire on each new input, when
several subscribers bind to one upstream reactor, or when the graph is the end of
a continuous stream and not one step of a workflow.

One package can declare both kinds, and the reconciler loads both from the same
package metadata.

## Declaration

A trigger-less graph is a `#[computation_graph]` with no `trigger`:

```rust
#[computation_graph(graph = {
    score -> decide,
    decide -> publish,
})]
pub mod decision_graph {
    use super::*;
    // The entry node reads the context of the calling task.
    pub async fn score(ctx: &Context<Value>) -> ScoreOutput { /* … */ }
    pub async fn decide(scored: &ScoreOutput) -> Decision { /* … */ }
    pub async fn publish(decision: &Decision) -> Value { /* … */ }
}
```

With no `trigger`, the macro emits a `TriggerlessGraphEntry` inventory entry in
place of a `ComputationGraphEntry`.

A task calls the graph by name:

```rust
#[task(invokes = computation_graph("decision_graph"))]
async fn score_inputs(ctx: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}
```

The generated `execute` runs the task body first. When the body returns `Ok`, it
runs the graph on a copy of the context, writes each terminal output into the
context under the name of its terminal node (here `publish`), runs the optional
`post_invocation` function, and then `on_success`.

## Where the graph is found

The task finds the graph by name in the inventory of its own binary. The graph
must therefore be built into the same binary as the task: the same application,
or the same package cdylib. A name that is not found, or that names a graph bound
to a reactor, fails the task with
`computation_graph '<name>' is not registered as a trigger-less graph in this
runtime`.

The host also registers each trigger-less graph of a package in its `Runtime`.
A cdylib's inventory is not visible to the host (see
[Inventory and runtime seeding](../inventory-and-runtime-seeding/)), so the
reconciler uses two FFI methods:

- **Method 7** (`get_triggerless_graph_metadata`) gives the names of the graphs
  and of their terminal nodes. The reconciler builds one host-side
  `TriggerlessGraphRegistration` per graph.
- **Method 8** (`invoke_triggerless_graph`) runs a graph inside the cdylib. The
  cdylib runs it on its own Tokio runtime and returns the terminal outputs as
  JSON. The host never drives a future across the FFI boundary.

Trigger-less graphs load in step 4 of the
[reconciler pipeline](../../service/reconciler-pipeline/), after triggers and
reactors and before the graphs bound to reactors and the workflows. Unload drops
the registration with `Runtime::unregister_triggerless_graph()`. There is
nothing to stop: a trigger-less graph has no running task.

## Errors

A graph that fails (a node panics, a value does not deserialize, a node returns
an error) gives `GraphResult::Error`. The task then fails with
`computation_graph '<name>' invocation failed: ...`, `on_failure` runs, and the
retry policy of the task applies.

The host adapter of method 8 (`registry/loader/ffi_triggerless_graph.rs`) adds
two cases:

- The cdylib reports failure with no message. The adapter uses
  `Graph '<name>' returned !success without an error message`. The panic
  details are in the log output of the plugin.
- The FFI call itself fails (the library was unloaded, a fidius error). The
  adapter reports `FFI invoke_triggerless_graph for '<name>' failed: ...`. This
  is an infrastructure fault; reload the package.

## See also

- [Computation graph reference](../../../reference/computation-graphs/): the
  `#[computation_graph]` macro.
- [Computation graph in a workflow task](../../../how-to/computation-graphs/computation-graph-in-workflow/).
- [FFI vtable reference](../../../reference/ffi-vtable/): methods 7 and 8.
- [Reconciler pipeline](../../service/reconciler-pipeline/): step 4.
