---
title: "Computation Graph in a Workflow Task"
description: "Wrap a trigger-less computation graph as a workflow task with #[task(invokes = computation_graph(...))]"
sidebar:
  order: 30
---

## Problem

You have a workflow whose tasks run on a cron schedule or from other triggers. One step of it is a computation graph with many nodes. The graph is deterministic and the compiler validates it. It reads an input, fans out, and makes one or more terminal outputs. You want to run the graph as a step inside the workflow, with no accumulator and no reactor. The graph reads its input from the context of the task and writes its terminal outputs back to that context.

This is the embedded computation graph pattern. You declare the graph with no trigger (no `trigger = reactor(...)` clause). A workflow task calls it with `invokes = computation_graph("name")`. There is no reactor, no accumulator and no event loop. The graph is a deterministic function that the task calls and waits for.

## When to use this pattern, and when to use a graph with a reactor

| | Graph in a workflow task | Graph bound to a reactor |
|---|---|---|
| **Started by** | The workflow that owns the task (cron, manual, upstream task) | A reactor that fires on accumulator data |
| **Input source** | The `Context<Value>` of the task (`ctx` in Python) | An `InputCache` that accumulators fill |
| **Lifecycle** | The workflow controls it: retries, timeouts and completion | The scheduler supervises it as a long-running item |
| **Use when** | The graph is one deterministic step in a larger workflow | One traversal of the graph is the unit of work |

Use this pattern when the graph must run one time after an upstream task completes. Use the reactor-bound form of [Tutorial 12](../../../tutorials/embed/12-full-pipeline/) when the graph must run each time its accumulators get new data.

## Declaration

### Rust

A trigger-less graph has no `trigger =` clause:

```rust
use cloacina::Context;
use serde_json::Value;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Score { pub value: f64 }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Confirmation { pub published: bool, pub value: f64 }

#[cloacina_macros::computation_graph(graph = {
    entry -> output,
})]
pub mod scoring_graph {
    use super::*;

    /// Entry node of a trigger-less graph: it receives the context of the
    /// workflow task. Read the inputs that you need by key.
    pub async fn entry(ctx: &Context<Value>) -> Score {
        let raw = ctx
            .get("input_value")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        Score { value: raw * 1.5 }
    }

    pub async fn output(input: &Score) -> Confirmation {
        Confirmation { published: true, value: input.value }
    }
}
```

The workflow task names the graph with a string. The macro generates the call:

```rust
#[cloacina_macros::task(
    invokes = computation_graph("scoring_graph"),
)]
async fn run_scoring(
    context: &mut cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), cloacina_workflow::TaskError> {
    // This work runs before the graph. It is optional.
    assert!(context.get("input_value").is_some());
    Ok(())
}
```

When this task runs, these steps occur:

1. Your function body runs. It can read and write `context`.
2. The generated call runs the graph. The entry node gets a copy of `context`.
3. The macro writes the output of each terminal node to `context`, under the name of the node. Here, `context.get("output")` returns the `Confirmation` struct as JSON.

If the graph has more than one terminal node, each output goes under its own name. Downstream tasks of the workflow read the outputs by key.

### Optional post-invocation hook

To run a step after the graph and before `on_success`, set `post_invocation`:

```rust
async fn after_scoring(
    ctx: &mut cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), cloacina_workflow::TaskError> {
    // ctx already contains the terminal outputs of the graph.
    let _ = ctx.insert("post_hook_ran", serde_json::json!(true));
    Ok(())
}

#[cloacina_macros::task(
    invokes = computation_graph("scoring_graph"),
    post_invocation = after_scoring,
)]
async fn run_scoring_with_post(
    ctx: &mut cloacina_workflow::Context<serde_json::Value>,
) -> Result<(), cloacina_workflow::TaskError> {
    Ok(())
}
```

The order is: your function body, the graph, the `post_invocation` hook, `on_success`. If you set `post_invocation` without `invokes`, the macro gives a compile error. If the hook returns an error, the task fails with `TaskError::ExecutionFailed`.

### Python

The Python form has the same shape. Declare a trigger-less graph (no `reactor=` argument on the builder). Bind it to a task with `invokes=`:

```python
import cloaca

with cloaca.WorkflowBuilder("scoring_workflow") as wf:
    wf.description("Score then publish")

    # Trigger-less graph: no reactor= argument on the builder.
    scoring_graph = cloaca.ComputationGraphBuilder(
        "scoring_graph",
        graph={"score": {}},
    )
    with scoring_graph:

        @cloaca.node
        def score(ctx):
            raw = ctx.get("input_value", 0.0)
            return {"value": raw * 1.5}

    @cloaca.task(invokes=scoring_graph)
    def run_scoring(ctx):
        # This work runs before the graph.
        return ctx
```

After `run_scoring` runs, `final_context["score"]` holds the dict that the terminal node `score` returns. Each terminal node puts its output under its own name.

`@cloaca.task` also accepts `post_invocation=callable` for the hook after the graph. The `with` block of the graph must come before the `@cloaca.task` that invokes it.

## How the input and the output change form

The adapter between the context and the graph uses JSON. The entry node gets the context of the task (`&Context<Value>` in Rust, `ctx` in Python). The macro does not unpack the context for you. Read the keys that you need.

Rust serializes each terminal output with `serde_json::to_value`. Python uses the standard JSON path. **A terminal output that does not serialize causes a panic in the task.** For trigger-less terminals, the macro generates `to_value(&result).unwrap_or_else(|e| panic!(...))`.

Thus each terminal type must implement `Serialize`. To give a value that does not serialize to a downstream task, serialize it yourself in the terminal node. Then deserialize it in the downstream task.

## What fails

The checks of a trigger-less graph occur at different times in Rust and in Python.

- **The graph name does not resolve, or it names a reactor-triggered graph.** In Rust, the macro does not check the name at compile time. The task fails at run time with `TaskError::ExecutionFailed`, and the message says that the graph `is not registered as a trigger-less graph in this runtime`. In Python, `@cloaca.task` raises an error at decoration time. The error says that the graph is not registered or that it is reactor-triggered.
- **The entry node has the wrong signature.** The entry node of a trigger-less graph must take `&Context<Value>` in Rust, or one `ctx` argument in Python. A trigger-less graph in Rust cannot declare cache inputs: the macro gives a compile error.
- **The graph returns an error.** The task fails with `TaskError::ExecutionFailed`, and the message names the graph.

## Worked example

This workflow gets a batch, scores it with an embedded graph, then publishes the result:

```rust
#[cloacina_macros::computation_graph(graph = { entry -> output })]
pub mod batch_scoring {
    use super::*;
    use cloacina::Context;
    use serde_json::Value;

    pub async fn entry(ctx: &Context<Value>) -> Score {
        let items = ctx
            .get("batch")
            .and_then(|v| v.as_array())
            .map(|a| a.len() as f64)
            .unwrap_or(0.0);
        Score { value: items * 10.0 }
    }

    pub async fn output(score: &Score) -> Confirmation {
        Confirmation { published: true, value: score.value }
    }
}

#[cloacina_macros::workflow(name = "nightly_report")]
mod nightly_report {
    use super::*;

    #[cloacina_macros::task]
    async fn fetch_batch(ctx: &mut Context<Value>) -> Result<(), TaskError> {
        ctx.insert("batch", serde_json::json!([1, 2, 3, 4, 5]))?;
        Ok(())
    }

    #[cloacina_macros::task(
        dependencies = ["fetch_batch"],
        invokes = computation_graph("batch_scoring"),
    )]
    async fn score_batch(_ctx: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[cloacina_macros::task(dependencies = ["score_batch"])]
    async fn publish(ctx: &mut Context<Value>) -> Result<(), TaskError> {
        let confirmation = ctx.get("output").expect("graph terminal must land");
        tracing::info!(?confirmation, "publishing score");
        Ok(())
    }
}
```

`fetch_batch` writes the batch to the context. `score_batch` invokes the graph, and the terminal `output` goes into the context as the JSON form of `Confirmation`. `publish` reads it. The retry, timeout and heartbeat rules of the workflow apply to `score_batch` as to all other tasks. If the graph fails, the task fails and the retry policy of the workflow applies.

## Related

- [Tutorial 10: Your First Computation Graph](../../../tutorials/embed/10-computation-graph/): the form that a reactor drives.
- [Tutorial 12: a full multi-source graph](../../../tutorials/embed/12-full-pipeline/): when one traversal of the graph is the unit of work.
- [Trigger-less Graphs (explanation)](../../../explanation/engine/trigger-less-graphs/): why trigger-less graphs are a primitive of their own.
