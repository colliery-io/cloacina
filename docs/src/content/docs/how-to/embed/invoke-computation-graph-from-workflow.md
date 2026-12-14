---
title: "Invoke a computation graph from a workflow task"
description: "Embed a computation graph as a single workflow task using #[task(invokes = computation_graph(\"name\"))]. The graph runs as one task in the workflow's quantum (COLLIERY-I-0100)."
sidebar:
  order: 19
---

A workflow task can **embed a computation graph** (COLLIERY-I-0100). The task runs the compiled graph one time for each execution of the task, with no reactor and no trigger of its own. The graph gets the task context as its input, and the outputs of the terminal nodes go back into the task context.

Use this form when a workflow needs a compiled, deterministic graph in one task, for example multi-stage scoring or a validation step. The embedded graph is a part of the task. It has no reactor and no health endpoint. If the runner retries the task, the graph runs again. If the task times out, the graph stops with the task. [Trigger-less Graphs](../../../explanation/engine/trigger-less-graphs/) compares this form with a graph that a reactor fires.

## Prerequisites

- A trigger-less `#[computation_graph]` in your crate, or a trigger-less graph in a package.
- The graph must be registered in the same process as the task when the task runs. For a graph in your crate, this is automatic. For a graph in a package, the runner (or the server) must load that package before the task runs.

## Procedure

### 1. Declare a trigger-less computation graph

Do not add a `trigger = reactor("...")` clause. The graph has the name of its module. Each entry node takes `ctx: &Context<Value>` as its only argument. The macro does not unpack the context: read the keys that you need. A trigger-less graph cannot declare cache inputs such as `score(orderbook)`:

```rust
use cloacina::{computation_graph, Context};

#[computation_graph(graph = {
    normalize -> score,
})]
pub mod decision_graph {
    use super::*;

    pub async fn normalize(ctx: &Context<serde_json::Value>) -> Normalized {
        let raw = ctx.get("raw_value").and_then(|v| v.as_f64()).unwrap_or(0.0);
        Normalized { value: raw / 100.0 }
    }

    pub async fn score(input: &Normalized) -> Score {
        Score { value: input.value, squared: input.value * input.value }
    }
}
```

Each terminal type must implement `Serialize`. Rust serializes each terminal output with `serde_json::to_value`; Python uses the standard JSON path.

:::caution
A terminal output that does not serialize causes a panic in the task. For trigger-less terminals, the macro generates `to_value(&result).unwrap_or_else(|e| panic!(...))`. To give a value that does not serialize to a downstream task, serialize it yourself in the terminal node. Then deserialize it in the downstream task.
:::

### 2. Invoke the graph from a `#[task]`

Use `invokes = computation_graph("name")`. The name is a string literal, the name of the graph module:

```rust
#[task(
    dependencies = ["prep"],
    invokes = computation_graph("decision_graph"),
)]
pub async fn score_inputs(ctx: &mut Context<Value>) -> Result<(), TaskError> {
    // The body runs first. Then the graph runs with a copy of the context.
    Ok(())
}
```

The task body runs before the graph. Use the body to prepare the context. After the graph completes, the context of `score_inputs` has the key `score` with the output of the terminal node `score`. Tasks downstream read it.

### 3. (Optional) Change the context after the graph

To run code after the graph, add `post_invocation = enrich_output` to the `#[task]`. The function has the same signature as a task body:

```rust
async fn enrich_output(ctx: &mut Context<Value>) -> Result<(), TaskError> {
    ctx.insert("processed_at", serde_json::json!(chrono::Utc::now().to_rfc3339()))?;
    Ok(())
}
```

The `post_invocation` function gets the merged context: the graph outputs and the changes of the task body. It runs before `on_success`. If it returns an error, the task fails. If you set `post_invocation` without `invokes`, the macro gives a compile error.

### 4. (Optional) Use Python

1. Declare the graph with `cloaca.ComputationGraphBuilder`. Do not give the `reactor=` argument.
2. In a `with` block, declare the nodes with `@cloaca.node`. The function names must agree with the keys of the `graph` dict.
3. Give the `ComputationGraphBuilder` object (not a string) to `@cloaca.task(invokes=...)`.

```python
import cloaca

decision_graph = cloaca.ComputationGraphBuilder("decision_graph", graph={
    "score": {"next": "dispatch"},
    "dispatch": {},
})

with decision_graph:
    @cloaca.node
    def score(ctx):            # entry node: gets the context of the task
        return {"score": 0.7}

    @cloaca.node
    def dispatch(score):       # terminal node: goes into the context under "dispatch"
        return score

@cloaca.task(invokes=decision_graph)
def score_inputs(ctx):
    return ctx
```

The `with` block must run before the `@cloaca.task` decorator that refers to it. The decorator checks the graph when it runs. If the graph is not registered, or if it has a `reactor=`, the decorator raises an error. `@cloaca.task` also accepts `post_invocation=`, which requires `invokes=`.

## Verification

`cloacinactl graph list` does not show an embedded graph. To make sure that the graph ran, examine the execution:

```sh
cloacinactl --profile prod execution status <exec_id>
```

The task that invokes the graph shows `Completed`. If the graph failed, the task shows `Failed`.

## Errors

| Failure | Result |
|---|---|
| A graph node returns an error | The task fails with `computation_graph '<name>' invocation failed: <error>`. If the task has retries, the runner runs the full task again, and the graph starts again from its entry nodes. |
| No trigger-less graph with the name is registered when the task runs | The task fails with `computation_graph '<name>' is not registered as a trigger-less graph in this runtime; ...`. The Rust macro does not check the name at compile time. |
| The `post_invocation` function returns an error | The task fails with `post_invocation callback failed: ...`. |
| The topology refers to a node that does not exist | The `#[computation_graph]` macro gives a compile error. |

The graph has no retry policy of its own. Set `retry_attempts` and `retry_backoff` on the `#[task]`.

## See also

- [Macro Reference](../../../reference/macros/): the full `#[task(invokes = computation_graph(...))]` syntax.
- Full example: [`examples/features/computation-graphs/cg-feature-tour`](https://github.com/colliery-io/cloacina/tree/main/examples/features/computation-graphs/cg-feature-tour).
