---
title: "Macro Reference"
description: "Reference for the #[task], #[workflow], #[trigger], #[computation_graph], and #[reactor] attribute macros"
sidebar:
  order: 8
---

The `cloacina-macros` crate has the procedural macros that declare workflows
and computation graphs. The macros generate trait implementations and
registration code, and check the declarations at compile time.

The [generated reference of `cloacina-macros`](../api/rust/cloacina-macros/)
gives the syntax of each macro, its attributes and their defaults, its
compile-time rules and the code that it generates. The macros show there as
plain functions. This page gives what a task author needs beyond that.

| Macro | Put it on | Declares |
|---|---|---|
| `#[task]` | a function | a task |
| `#[workflow]` | a `pub mod` of `#[task]` functions | a workflow |
| `#[trigger]` | a function | a poll trigger or a cron trigger |
| `#[computation_graph]`, `#[reactor]` | a `mod` of node functions; a unit struct | a computation graph and its reactor; see the [Computation Graph Reference](../computation-graphs/) |
| `#[passthrough_accumulator]`, `#[stream_accumulator]`, `#[batch_accumulator]`, `#[polling_accumulator]`, `#[state_accumulator]` | a function | a graph source |
| `#[constructor]`, `constructor_provider!` | a struct; a crate | a WASM constructor and its provider |

```rust
use cloacina::{task, workflow, Context, TaskError};
use serde_json::Value;

#[workflow(name = "etl_pipeline", description = "Extract, transform, and load data")]
pub mod etl_pipeline {
    use super::*;

    #[task(retry_attempts = 3, timeout_seconds = 600)]
    pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(dependencies = ["extract"])]
    pub async fn load(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }
}
```

## #[task]

Each error that the task function returns, a `TaskError` too, becomes
`TaskError::ExecutionFailed`, with the `Debug` text of the error as its
message. The generated reference gives the attributes, the retry and
trigger-rule syntax, the function signature, the order of the callbacks and
the code fingerprint.

### Pool and requests

`pool`, `cpu` and `memory` tell a fleet of agents where a task runs and how
much room it needs. A memory request is also the memory limit of the task.
The in-process executor does not read them. The
[fleet page](../../explanation/service/execution-agent-fleet/#how-a-task-is-placed)
tells how the server places a task, the
[limits of a worker process](../../explanation/service/execution-agent-fleet/#worker-processes-and-limits),
and [what a publish checks](../../explanation/service/execution-agent-fleet/#what-a-publish-checks).
With `inline = true`, the agent runs the task in the agent process, not in a
worker process.

### TaskHandle

The function can have a second parameter named `handle` or `task_handle`, of
type `&mut TaskHandle`. The executor then gives the task a handle at run
time. The handle controls the concurrency slot of the task.

```rust
use cloacina::TaskHandle;
use std::time::Duration;

#[task]
pub async fn wait_for_file(
    context: &mut Context<Value>,
    handle: &mut TaskHandle,
) -> Result<(), TaskError> {
    handle.defer_until(
        || async { std::path::Path::new("/data/input.csv").exists() },
        Duration::from_secs(5),
    ).await.map_err(|e| TaskError::ExecutionFailed {
        message: format!("defer_until failed: {e}"),
        task_id: "wait_for_file".into(),
        timestamp: chrono::Utc::now(),
    })?;
    Ok(())
}
```

| Method | Signature | Description |
|--------|-----------|-------------|
| `defer_until` | `async fn(&mut self, condition: F, poll_interval: Duration) -> Result<(), ExecutorError>` | Releases the concurrency slot, polls `condition` at `poll_interval`, and claims the slot again when `condition` is `true`. |
| `is_slot_held` | `fn(&self) -> bool` | Returns `true` if the handle holds a concurrency slot now. |
| `task_execution_id` | `fn(&self) -> UniversalUuid` | Returns the task execution ID of this invocation. |

See [Task Deferral Architecture](../../explanation/engine/task-deferral/) for the full lifecycle and [Tutorial 08](../../tutorials/embed/08-task-deferral/) for a walkthrough.

### Logging from a task

Use the `tracing` macros or the `log` crate in a task. This works in an embedded workflow and in a packaged workflow.

```rust
#[task(id = "load")]
pub async fn load(context: &mut Context<Value>) -> Result<(), TaskError> {
    tracing::info!(rows = 3, "loaded the batch");
    Ok(())
}
```

The process that runs the task writes the line with its own logger, in the span of the attempt. Thus the line has the IDs of the task: tenant, workflow, run, task and attempt.

In a packaged workflow, `cloacina_workflow_plugin::package!()` sends the `tracing` events and the `log` records of the package to that process. The filter of the process selects each line by its level and its target. The fields of an event come after the message, as `name=value`.

The process does not keep the spans that the task opens itself, for example with `#[instrument]` or `info_span!`. If the task starts a thread or a tokio task, a line from it has no IDs.

`println!` and `eprintln!` write to the standard output and the standard error of the process, with no IDs.
See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/).

## #[workflow]

The generated reference gives the attributes, the declared params, the build
modes (embedded and packaged) and the compile-time rules.

### Declared params

`params(name: Type [= default], ...)` declares the typed inputs that a caller
can give to an execution. A workflow that a trigger or a cron schedule fires
gets no params from a caller, so give a default to each of its params. In
Python, use `@cloaca.workflow_params(...)`. See
[Declare workflow inputs](../../how-to/embed/declare-workflow-inputs/).

### Compile-time validation

A dependency on a task that is not in the workflow, a dependency cycle, and
two nodes with one ID are compile errors. The generated reference gives each
rule.

## #[trigger]

A poll trigger (`poll_interval`) calls the function body at each interval. A
cron trigger (`cron`) fires the workflow on the schedule, and the macro
ignores the function body. `max_active_runs` is from 1 to 2147483647. The
generated reference gives the attributes and the validation rules.

A poll trigger function returns
`Result<TriggerResult, cloacina_workflow::TriggerError>`. The crate `cloacina`
has a second type with the same name, `cloacina::TriggerError`, for the errors
of the scheduler. `?` converts it to the type of `cloacina_workflow`.

A poll trigger function can take one parameter, the cursor
(`cursor: Option<serde_json::Value>`): the cursor that the last poll returned,
or `None`. With the parameter, the function returns
`Result<(TriggerResult, Option<serde_json::Value>), TriggerError>`. The second
value is the cursor for the next poll; `None` clears it. A function without the
parameter keeps its cursor.

The engine saves the cursor with a fire, in the transaction that creates the
run, and on a skip. A failed poll or a failed fire keeps the old cursor. The
limit is 64 KiB of JSON text; a larger cursor fails the poll. See
[Keep a Trigger Cursor](../../how-to/workflows/keep-a-trigger-cursor/).

A provider member can run a poll trigger. Put `#[trigger]` on a unit struct
and name the member with `from` and `constructor`. `config`, `grants` and
`runtime` have the grammar of `constructor!`. The trigger name is the struct
name, or `name`. A member trigger needs `poll_interval`; `cron` with a member
is a compile error. See
[A trigger or a reactor from a provider](../../how-to/constructors/consume-a-provider/#a-trigger-or-a-reactor-from-a-provider).

`poll_timeout` (for example `"90s"`) is the time limit of one poll. At the
limit, the poll fails and fires nothing. `poll_timeout` with `cron` is a
compile error. The default is:

| The trigger | Where the poll runs | Default |
|---|---|---|
| A function | In an embedded runner | `trigger_poll_timeout` (30 s) |
| A function | On an agent | `--fleet-poll-timeout-s` (30 s) |
| A provider member | In a runner or on an agent | 60 s |

On an agent, the limit is in whole seconds, and a part of a second counts as
one. The maximum is 24 hours. The agent stops the worker process of the poll
at the limit. A poll holds one slot of the agent while it runs.

On a server, a poll runs on an agent of the tenant of the package. See
[Poll triggers on agents](../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents)
and [missed fire times](../../explanation/engine/cron-scheduling/#missed-execution-handling).

## See Also

- [Computation Graph Reference](../computation-graphs/): `#[computation_graph]`, `#[reactor]` and the accumulator macros
- [Errors Reference](../errors/): the `TaskError` and `TriggerError` variants
- [cloacina-testing API](../testing-crate/): how to test tasks without a database
