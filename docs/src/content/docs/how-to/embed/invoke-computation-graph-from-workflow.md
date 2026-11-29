---
title: "Invoke a computation graph from a workflow task"
description: "Embed a computation graph as a single workflow task using #[task(invokes = computation_graph(\"name\"))]. The graph runs as one task in the workflow's quantum (CLOACI-I-0101)."
sidebar:
  order: 19
---

A computation graph is usually a standalone primitive that a reactor fires.
But a workflow task can also **embed a graph** (CLOACI-I-0101). The task then
runs the compiled graph function as a part of the task. The graph runs one
time for each execution of the task, with no reactor and no trigger of its
own. The graph gets the task context as its input, and the outputs of the
terminal nodes go back into the task context.

Use this form when a workflow needs a compiled, deterministic graph in one
task, but does not need a reactor. Examples are multi-stage scoring,
deterministic data transforms with branches, and validation steps.

## Background

**A computation graph is a directed acyclic graph (DAG),
and one traversal is the unit of schedule and execution.** In the standalone
form, a reactor keeps the input cache and the dirty flags. In the embedded
form, the workflow task is the trigger. The graph runs one time, with the
context that the task received.

| Property | Standalone graph (reactor fires it) | Embedded graph (workflow task) |
|---|---|---|
| Fired by | A reactor, when accumulators deliver data | The workflow task that invokes it |
| Input source | The `InputCache` of the reactor, filled by accumulators | The `Context<Value>` of the task |
| Lifecycle | A long-running primitive that the scheduler supervises | Part of the task: retries, timeouts and completion are those of the task |
| Use when | The traversal is the unit of work | The graph is one deterministic step in a larger workflow |

The embedded graph is a part of the task. It has no fast-fire path, no
reactor and no health endpoint of its own. The graph runs inside the task.
If the runner retries the task, the graph runs again. If the task times out,
the graph stops with the task.

## Prerequisites

- A trigger-less `#[computation_graph]` in your crate, or a trigger-less
  graph in a package.
- A workflow with a task that invokes the graph.
- The graph must be registered in the same process as the task when the
  task runs. For a graph in your crate, this is automatic. For a graph in a
  package, the runner (or the server) must load that package.

## Procedure

### 1. Declare a trigger-less computation graph

Do not add a `trigger = reactor("...")` clause. The graph has the name of its
module. Each entry node takes `ctx: &Context<Value>` as its only argument. A
trigger-less graph cannot declare cache inputs such as `score(orderbook)`:

```rust
use cloacina::{computation_graph, Context};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Normalized {
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Score {
    pub value: f64,
    pub squared: f64,
}

#[computation_graph(graph = {
    normalize -> score,
})]
pub mod decision_graph {
    use super::*;

    /// The entry node reads the context of the task that invokes the graph.
    pub async fn normalize(ctx: &Context<serde_json::Value>) -> Normalized {
        let raw = ctx.get("raw_value").and_then(|v| v.as_f64()).unwrap_or(0.0);
        Normalized { value: raw / 100.0 }
    }

    pub async fn score(input: &Normalized) -> Score {
        Score { value: input.value, squared: input.value * input.value }
    }
}
```

### 2. Invoke the graph from a `#[task]`

Use `invokes = computation_graph("name")`. The name is a string literal, the
name of the graph module:

```rust
use cloacina::{task, workflow, Context, TaskError};
use serde_json::Value;

#[workflow(
    name = "score_and_dispatch",
    description = "Workflow that invokes a trigger-less computation graph",
)]
pub mod score_and_dispatch {
    use super::*;

    #[task]
    pub async fn prep(ctx: &mut Context<Value>) -> Result<(), TaskError> {
        ctx.insert("raw_value", serde_json::json!(250.0))?;
        Ok(())
    }

    #[task(
        dependencies = ["prep"],
        invokes = computation_graph("decision_graph"),
    )]
    pub async fn score_inputs(ctx: &mut Context<Value>) -> Result<(), TaskError> {
        // The body runs first. Then the code that the macro adds runs the
        // graph with a copy of the context. It writes the output of each
        // terminal node into the context, under the name of that node.
        Ok(())
    }
}
```

The task body runs before the graph. Use the body to prepare the context.
After the graph completes, the context of `score_inputs` has the key `score`
with the output of the terminal node `score`. Tasks downstream read it.

### 3. (Optional) Change the context after the graph

To run code after the graph, add `post_invocation`:

```rust
#[task(
    dependencies = ["prep"],
    invokes = computation_graph("decision_graph"),
    post_invocation = enrich_output,
)]
pub async fn score_inputs(ctx: &mut Context<Value>) -> Result<(), TaskError> {
    // Work before the graph: prepare the input keys.
    Ok(())
}

async fn enrich_output(ctx: &mut Context<Value>) -> Result<(), TaskError> {
    // Work after the graph: add fields, validate the output.
    ctx.insert("processed_at", serde_json::json!(chrono::Utc::now().to_rfc3339()))?;
    Ok(())
}
```

The `post_invocation` function runs after the graph completes. It gets the
merged context: the graph outputs and the changes of the task body. It runs
before `on_success`. If it returns an error, the task fails. If you set
`post_invocation` without `invokes`, the macro gives a compile error.

### 4. (Optional) Use Python

The Python API has the same shape:

1. Declare the graph with `cloaca.ComputationGraphBuilder`. Do not give the
   `reactor=` argument.
2. In a `with` block, declare the nodes with `@cloaca.node`. The function
   names must agree with the keys of the `graph` dict.
3. Give the `ComputationGraphBuilder` object to `@cloaca.task(invokes=...)`.

```python
import cloaca

# Embedded graph: no reactor= argument. The entry node gets the task context.
decision_graph = cloaca.ComputationGraphBuilder("decision_graph", graph={
    "score": {"next": "normalize"},
    "normalize": {"next": "dispatch"},
    "dispatch": {},
})

with decision_graph:
    @cloaca.node
    def score(ctx):            # entry node: gets the context of the task
        return {"score": 0.7}

    @cloaca.node
    def normalize(score):      # downstream node: gets the upstream output
        return {"normalized": score["score"]}

    @cloaca.node
    def dispatch(normalized):  # terminal node: the return value goes into
        return normalized      # the task context under "dispatch"

@cloaca.task(invokes=decision_graph)
def score_inputs(ctx):
    # The decorator runs the graph after this body.
    return ctx
```

Notes on the Python API:

- `invokes=` takes the `ComputationGraphBuilder` object, not a string.
- The `with` block must run before the `@cloaca.task` decorator that refers
  to it.
- The decorator checks the graph when it runs. If the graph is not
  registered, or if it has a `reactor=`, the decorator raises an error.
- `@cloaca.task` also accepts `post_invocation=`. It requires `invokes=`.

For more about Python graphs, see the
[Python computation graph tutorial](../../../tutorials/embed/10-computation-graph/).

## Verification

An embedded graph has no operational surface. `cloacinactl graph list` does
not show it, and it has no health endpoint. To make sure that the graph ran,
examine the execution:

```sh
cloacinactl --profile prod execution status <exec_id>
```

The task that invokes the graph shows `Completed`. If the graph failed, the
task shows `Failed`.

## Errors

| Failure | Result |
|---|---|
| A graph node returns an error | The task fails with the message `computation_graph '<name>' invocation failed: <error>`. If the task has retries, the runner runs the full task again, and the graph starts again from its entry nodes. |
| No trigger-less graph with the name is registered when the task runs | The task fails with the message `computation_graph '<name>' is not registered as a trigger-less graph in this runtime; ...`. |
| The `post_invocation` function returns an error | The task fails with the message `post_invocation callback failed: ...`. |
| The topology refers to a node that does not exist | The `#[computation_graph]` macro gives a compile error. |

The graph has no retry policy of its own. Retries are a property of the
task. Set `retry_attempts` and `retry_backoff` on the `#[task]`.

## Embedded form or standalone form

| You want | Use |
|---|---|
| The graph as one deterministic step in a larger workflow | This procedure (`invokes = computation_graph(...)`) |
| The graph to fire on each accumulator boundary, in-process, with minimum latency | A standalone graph with `#[computation_graph(trigger = reactor("name"))]`. See [Tutorial 10](../../../tutorials/embed/10-computation-graph/). |
| A workflow that a reactor firing starts (durable, not in-process) | [Subscribe a workflow to a reactor](../subscribe-workflow-to-reactor/) |

## Not in this guide

- **How to write the graph.** See [Tutorial 10 — Your First Computation Graph](../../../tutorials/embed/10-computation-graph/).
- **How to call the compiled graph function directly.** That is the library
  API. This guide is about the embedded form that the macro makes.
- **A graph in a package.** The procedure is the same. The runner must load
  the package before the task runs.

## See also

- [Trigger-less Graphs](../../../explanation/engine/trigger-less-graphs/) — the explanation of the embedded form.
- [Computation Graph as Workflow Task](../../computation-graphs/computation-graph-in-workflow/) — the related guide from the graph side.
- [Macro Reference](../../../reference/macros/) — the full `#[task(invokes = computation_graph(...))]` syntax.
- Full example: [`examples/features/computation-graphs/cg-feature-tour`](https://github.com/colliery-io/cloacina/tree/main/examples/features/computation-graphs/cg-feature-tour).
