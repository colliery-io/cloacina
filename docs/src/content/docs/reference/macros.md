---
title: "Macro Reference"
description: "Complete reference for the #[task], #[workflow], #[trigger], #[computation_graph], and #[reactor] attribute macros"
sidebar:
  order: 8
---

Cloacina has five procedural attribute macros to write workflows and computation graphs. The macros generate trait implementations and registration code. They also check the declarations at compile time.

- **`#[task]`**, **`#[workflow]`** and **`#[trigger]`** declare workflows. This page gives their full reference.
- **`#[computation_graph]`** and **`#[reactor]`** declare computation graphs. The section [Computation-graph macros](#computation-graph-macros) gives a summary. The [Computation Graph Reference](../computation-graphs/) gives the full reference.

The crate also has the accumulator macros and the constructor macros. The accumulator macros declare graph sources. The constructor macros declare WASM providers. The [Computation Graph Reference](../computation-graphs/) and the constructor guides describe them.

```rust
use cloacina::{task, workflow, Context, TaskError};
use serde_json::Value;
```

## #[task]

Put `#[task]` on a function to declare a task. The attributes set the retry policy, the dependencies, the trigger rules and the callbacks.

### Syntax

```rust
#[task(
    id = "my_task",
    dependencies = ["dep_a", "dep_b"],
    retry_attempts = 3,
    retry_backoff = "exponential",
    retry_delay_ms = 1000,
    retry_max_delay_ms = 60000,
    retry_condition = "all",
    retry_jitter = true,
    timeout_seconds = 600,
    pool = "large",
    cpu = "4",
    memory = "32Gi",
    inline = false,
    trigger_rules = always,
    on_success = my_success_handler,
    on_failure = my_failure_handler,
)]
pub async fn my_task(context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}
```

### Attributes

An attribute that is not in this table is a compile error.

| Attribute | Type | Required | Default | Description |
|---|---|---|---|---|
| `id` | string literal | no | function name | The task ID in its workflow. Dependencies refer to this ID. |
| `dependencies` | array of string literals | no | `[]` | The IDs of the tasks that must complete before this task runs. |
| `retry_attempts` | integer | no | `3` | The maximum number of attempts. |
| `retry_backoff` | string literal | no | `"exponential"` | The backoff strategy between retries. See [Backoff Strategies](#backoff-strategies). |
| `retry_delay_ms` | integer | no | `1000` | The initial delay between retries, in milliseconds. |
| `retry_max_delay_ms` | integer | no | `60000` | The maximum delay between retries, in milliseconds. The retry defaults are those of `RetryPolicy::default()`. |
| `retry_condition` | string literal | no | `"all"` | The errors that cause a retry: `"never"`, `"all"` or `"transient"`. See [Retry Conditions](#retry-conditions). |
| `retry_patterns` | array of string literals | no | -- | Retry only when the error message contains one of these strings. Not with `retry_condition`. See [Retry Conditions](#retry-conditions). |
| `retry_jitter` | boolean | no | `true` | If `true`, each retry delay changes by a random factor from 0.75 to 1.25. |
| `timeout_seconds` | integer (> 0) | no | -- | The time limit of the task, in seconds. It replaces the limit of the executor for this task. In process, that is `task_timeout`. On a [fleet of agents](../../explanation/service/execution-agent-fleet/#time-limits-and-retries), that is the server default (`--fleet-task-timeout-s`), and the server maximum caps the value. An attempt that runs past the limit fails as a timeout. `0` is a compile error. |
| `pool` | string literal | no | `"default"` | The [agent pool](../../explanation/service/execution-agent-fleet/#agent-pools) of the task on a fleet. A task with a pool runs only on an agent of that pool. A task with no pool runs only on the pool `default`. The name rule: lowercase letters, digits and `-`, a letter or digit at each end, 40 characters at most. See [Pool and requests](#pool-and-requests). |
| `cpu` | string literal | no | -- | The CPU request, a Kubernetes quantity above zero: `"500m"`, `"4"`. The fleet puts the task on an agent that has this much CPU free. |
| `memory` | string literal | no | -- | The memory request, a Kubernetes quantity above zero: `"512Mi"`, `"32Gi"`. The fleet puts the task on an agent that has this much memory free. The agent stops the task if it uses more. |
| `inline` | boolean | no | `false` | On a fleet, the agent runs the task in the agent process, not in a worker process. Use it for a short task that uses little memory and runs often. See [Inline tasks](#inline-tasks). |
| `priority` | integer, 0 to 10 | no | the priority of the workflow | The priority of the task. 0 is the highest and 10 is the lowest. It sets the order of the task among the waiting tasks with the same workflow priority. A value outside 0 to 10 is a compile error. See [Priority](../../explanation/priority/). |
| `trigger_rules` | expression | no | `always` | The trigger rule expression that controls when the task runs. See [Trigger Rules](#trigger-rules). |
| `on_success` | expression (path) | no | -- | An async callback that runs after the task succeeds. Signature: `async fn(&str, &Context<Value>) -> Result<(), E>`. |
| `on_failure` | expression (path) | no | -- | An async callback that runs after the task fails. Signature: `async fn(&str, &TaskError, &Context<Value>) -> Result<(), E>`. |
| `invokes` | call expression | no | -- | Runs a trigger-less computation graph as part of this task. Form: `invokes = computation_graph("name")`. See [Invoke a computation graph from a workflow task](../../how-to/embed/invoke-computation-graph-from-workflow/). |
| `post_invocation` | expression (path) | no | -- | An async callback that runs after the invoked graph completes. It gets the merged context. Signature: `async fn(&mut Context<Value>) -> Result<(), E>`. Without `invokes`, it is a compile error. |

If a callback returns an error, the task writes the error to standard error with `eprintln!`. The callback error does not change the result of the task.

The generated `execute` runs these steps in this order:

1. It runs the task function.
2. If the function fails, it calls `on_failure` and returns the error.
3. If the task has `invokes`, it runs the graph with a copy of the context. It writes the output of each terminal node into the context under the name of that node. A terminal node that did not run, such as one on a branch of a routing node that the graph did not take, writes no key. A graph run that does not name its outputs (a registration not made by `#[computation_graph]`) has its outputs matched to the terminal names by position.
4. If the task has `post_invocation`, it calls the callback.
5. It calls `on_success`.

If the runtime has no graph with that name, or if the graph or `post_invocation` fails, the task calls `on_failure` and fails. A terminal output that is not a JSON value fails the task the same way; the error names the terminal node. A graph made by `#[computation_graph]` gives JSON values.

### Pool and requests

`pool`, `cpu` and `memory` tell the
[fleet of agents](../../explanation/service/execution-agent-fleet/#how-a-task-is-placed)
where a task runs and how much room it needs. All three are optional.

```rust
#[task(pool = "large", cpu = "4", memory = "32Gi")]
pub async fn load_history(context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}

#[task(memory = "512Mi")]
pub async fn summarize(context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}
```

- The macro checks the values. These values are a compile error at the
  attribute:
  - a pool name that breaks the name rule
  - a quantity that is not a Kubernetes quantity above zero, for example
    `"32GB"`, `"0"` or `cpu = 4` with no quotes
- A quantity is a number with no suffix (`"4"`, `"0.5"`), or a number with
  a suffix. The decimal suffixes are `n`, `u`, `m`, `k`, `M`, `G`, `T`, `P`
  and `E`. The binary suffixes are `Ki`, `Mi`, `Gi`, `Ti`, `Pi` and `Ei`.
- The fleet counts CPU in millicores and memory in bytes. It rounds both up.
- **The server uses a request for placement.** The server counts the
  requests of the running tasks on each agent. It sends a task to an agent
  where the request still fits.
- **A memory request is also the limit of the task.** On an agent, a task
  runs in its own worker process. If a task asks for `2Gi` and uses more,
  the agent stops it. The task fails with
  `task exceeded its memory limit of 2Gi`. The other tasks on the agent
  continue. Ask for the peak memory of the task.
- A CPU request is not a limit. See
  [worker processes and limits](../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).
- A task with no request counts as the share of one slot of its agent. The
  share is the capacity that the agent offers to tasks, divided by its
  maximum concurrency. That share is also the memory limit of the task.
- When you publish a package, the server checks each task. If a task names
  a pool that the tenant does not have, the publish fails. If a task asks
  for more than one agent of its pool can hold, the publish fails. The
  error names the task. See
  [what a publish checks](../../explanation/service/execution-agent-fleet/#what-a-publish-checks).
- The in-process executor does not read these attributes. They apply only
  when a fleet runs the tasks.

### Inline tasks

On a fleet of agents, a task runs in a worker process. This is a new
process that opens the library of the package, or a
[warm worker](../../explanation/service/execution-agent-fleet/#warm-workers).
A warm worker has the library open from a task of the same package version
and tenant. `inline = true` tells the agent to run the task in the agent
process.

```rust
#[task(inline = true)]
pub async fn stamp(context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}
```

- An inline task does not start a process or load the package for each
  run. The agent loads a package one time and keeps it.
- An inline task has no memory limit, and the agent does not stop it. At
  the time limit, the agent stops its wait for the task. A blocking body
  continues to run.
- If an inline task crashes, the agent stops, and all tasks on the agent
  stop with it.
- The `pool`, `cpu` and `memory` of an inline task still count for
  placement.
- The default is `false`. A task runs in a worker process unless it sets
  `inline = true`.
- The in-process executor does not read the attribute.

See [worker processes and limits](../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).

### Backoff Strategies

| Value | Behavior |
|---|---|
| `"fixed"` | The delay is `retry_delay_ms` before each retry. |
| `"linear"` | The delay is `retry_delay_ms` multiplied by the attempt number (1x, 2x, 3x, ...). |
| `"exponential"` | The delay doubles at each attempt (base 2, multiplier 1.0). |

`retry_max_delay_ms` caps the delay of each strategy.

Any other `retry_backoff` string is a compile error. The error lists the
three values.

### Retry Conditions

| Value | Behavior |
|---|---|
| `"never"` | The task does not retry. |
| `"all"` | The task retries on all errors. |
| `"transient"` | The task retries only on transient errors. |

Any other `retry_condition` string is a compile error. The error lists the
three values and names `retry_patterns`.

`retry_patterns = ["rate limit", "5xx"]` gives a list of error patterns.
The task retries only when the error message contains one of them. The
match is not case-sensitive. The list must have one or more strings.
`retry_condition` and `retry_patterns` on the same task are a compile
error.

### Trigger Rules

A trigger rule is an expression that the macro reads at compile time. It
controls if the task runs:

| Expression | Description |
|---|---|
| `always` | The task runs when its dependencies are complete. |
| `task_success("task_id")` | The task runs only if the named task succeeded. |
| `task_failed("task_id")` | The task runs only if the named task failed. |
| `task_skipped("task_id")` | The task runs only if the named task was skipped. |
| `context_value("key", operator, value)` | The task runs if the comparison of a context value is true. |
| `all(cond1, cond2, ...)` | The task runs when all conditions are true. |
| `any(cond1, cond2, ...)` | The task runs when one or more conditions are true. |
| `none(cond1, cond2, ...)` | The task runs when no condition is true. |

**Context value operators:** `equals`, `not_equals`, `greater_than`, `less_than`, `contains`, `not_contains`, `exists`, `not_exists`

**Example:**

```rust
#[task(
    dependencies = ["process"],
    trigger_rules = any(
        task_failed("process"),
        context_value("force_cleanup", equals, true)
    )
)]
pub async fn cleanup(context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}
```

### Function Signature

The task function must obey these rules:

1. It has a context parameter of type `&mut Context<Value>`. The name of the parameter is `context`, `_context`, or a name that starts with `context`.
2. It returns `Result<(), E>`. If the error is not a `TaskError`, the task converts it to `TaskError::ExecutionFailed` with its `Debug` text. The macro reads `Result<()>` with one type argument as `Result<(), TaskError>`.
3. It is `async` or synchronous. The macro accepts both.

The function can have a second parameter named `handle` or `task_handle`, of type `&mut TaskHandle`. A `TaskHandle` controls the concurrency slot of the task. If the macro finds a parameter with one of these names, the generated `Task` returns `true` from `requires_handle()`. The executor then makes a `TaskHandle` and gives it to the task at run time.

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

    // The file exists, and the task has its slot again.
    Ok(())
}
```

`TaskHandle` methods:

| Method | Signature | Description |
|--------|-----------|-------------|
| `defer_until` | `async fn(&mut self, condition: F, poll_interval: Duration) -> Result<(), ExecutorError>` | Releases the concurrency slot, polls `condition` at `poll_interval`, and claims the slot again when `condition` is `true`. |
| `is_slot_held` | `fn(&self) -> bool` | Returns `true` if the handle holds a concurrency slot now. |
| `task_execution_id` | `fn(&self) -> UniversalUuid` | Returns the task execution ID of this invocation. |

See [Task Deferral Architecture](../../explanation/engine/task-deferral/) for the full lifecycle and [Tutorial 08](../../tutorials/embed/08-task-deferral/) for a walkthrough.

### Generated Code

The macro generates these items:

1. The original function, without changes, so that you can test it directly.
2. A `{PascalCase}Task` struct that implements `cloacina_workflow::Task`.
3. A `{fn_name}_task()` function that returns a new struct.
4. On the struct: `new()`, `with_dependencies()`, and the static methods `dependency_task_ids()` and `code_fingerprint()`.
5. On the struct: the methods `create_retry_policy(&self)` and `trigger_rules(&self)`.

A task ID is unique in its workflow. Two workflows in one crate may each have a task with the same ID. The `#[workflow]` macro checks the IDs of its module (see [Compile-Time Validation](#compile-time-validation)).

### Task documentation (`what:` / `why:`)

The doc comment of a task is its documentation. Put a `what:` or `why:` marker at the start of a line. The marker sends the next doc text to the `what` or `why` field of the task. The markers are not case-sensitive. If the comment has no markers, the full comment becomes `what`, and `why` is empty.

```rust
#[task(id = "validate")]
/// what: validates the incoming order
/// why: downstream pricing assumes a clean order
pub async fn validate(context: &mut Context<Value>) -> Result<(), TaskError> {
    Ok(())
}
```

The compiler reads these fields from the source when it builds the package. The parser is `crates/cloacina-compiler/src/doc_parse.rs`. The compiler stores the fields with the build. Each task shows them on `WorkflowTaskNode` as `doc_what` and `doc_why`.

The parser never fails the build. A task with no doc comment adds nothing. The same rules apply to the docstrings of Python `@task` functions.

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

In a packaged workflow, `cloacina::package!()` sends the `tracing` events and the `log` records of the package to that process. The filter of the process selects each line by its level and its target. The fields of an event come after the message, as `name=value`.

The process does not keep the spans that the task opens itself, for example with `#[instrument]` or `info_span!`. If the task starts a thread or a tokio task, a line from it has no IDs.

`println!` and `eprintln!` write to the standard output and the standard error of the process, with no IDs.
See [Find a Task's Logs](../../how-to/service/find-a-tasks-logs/).

## #[workflow]

Put `#[workflow]` on a `pub mod` that contains `#[task]` functions. The macro finds the tasks, checks the dependencies and generates the registration code.

### Syntax

```rust
#[workflow(name = "etl_pipeline", description = "Extract, transform, and load data")]
pub mod etl_pipeline {
    use super::*;

    #[task]
    pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(dependencies = ["extract"])]
    pub async fn transform(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(dependencies = ["transform"])]
    pub async fn load(context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }
}
```

The module must contain one or more `#[task]` functions or `constructor!(...)` nodes. Refer to the constructor guides for `constructor!(...)`.

### Attributes

An attribute that is not in this table is a compile error.

| Attribute | Type | Required | Default | Description |
|---|---|---|---|---|
| `name` | string literal | yes | -- | The workflow name. Registration and execution use it. |
| `description` | string literal | no | -- | A description of the workflow. |
| `tenant` | string literal | no | `"public"` | The tenant of the workflow. |
| `author` | string literal | no | -- | The author of the workflow. |
| `triggers` | list of string literals and `reactor(..)` entries | no | -- | A string names a trigger that this workflow subscribes to. At load, the reconciler binds each named trigger to this workflow. `reactor("name", when = "<CEL>")` subscribes the workflow to a reactor. See [Reactor subscriptions](#reactor-subscriptions). |
| `priority` | integer, 0 to 10 | no | `5` | The priority of the workflow. 0 is the highest and 10 is the lowest. The server dispatches the waiting tasks of a workflow with a higher priority first. Each task of an execution gets this priority, unless the task sets its own. A value outside 0 to 10 is a compile error. See [Priority](../../explanation/priority/). |
| `params` | param list | no | -- | The typed inputs of an execution. See [Declared params](#declared-params). |
| `secrets` | name list | no | -- | `secrets( name1, name2, ... )`: the required encrypted inputs. Bind each one at execute time with `{"$secret": "secret-name"}`. A name given two times is a compile error. A name that is also a param name is a compile error. |

### Declared params

`params( name: Type [= default], … )` declares the inputs that a caller can inject into the workflow.
Each param becomes an `InputSlot` with a JSON Schema type, from `schemars`.
The workflow shows the slots in `declared_params`. The web UI shows them as a typed form in the Run-workflow dialog.

- A bare `name: Type` is a **required** param.
- `name: Type = expr` is **optional**, with that default.
- A param name given two times is a compile error.

At run time, the declared params do nothing. The execute API checks them. Thus a workflow that a trigger or a cron schedule fires usually gives a default to each param.

```rust
#[workflow(
    name = "etl_pipeline",
    params(
        source_id: String,        // required
        batch_size: u32 = 500,    // optional, default 500
        dry_run: bool = false,    // optional, default false
    )
)]
mod etl_pipeline { /* … */ }
```

In Python, use `@cloaca.workflow_params(source_id=str, batch_size=(int, 500))`
on the entry task of the workflow. See
[Declare workflow inputs](../../how-to/embed/declare-workflow-inputs/).

### Reactor subscriptions

`reactor("name")` or `reactor("name", when = "<CEL>")` in `triggers` subscribes
the workflow to a reactor. Each firing of the reactor starts the workflow, when
the CEL condition `when` holds. The condition can use `payload`, `reactor` and
`tenant`.

```rust
#[workflow(
    name = "incident_response",
    triggers = ["nightly", reactor("pricing", when = "payload.quote.price > 100")],
)]
mod incident_response { /* … */ }
```

- The macro checks the form only: an empty name, an empty `when`, an unknown
  argument or a reactor listed two times is a compile error.
- The package carries the list in its metadata (`reactor_subscriptions` of
  `PackageTasksMetadata`, `workflow_reactor_subscriptions` of the metadata
  document).
- When the package loads, the registry reconciler checks each condition and
  writes one subscription row for each reactor, in the tenant of the package.
  A condition that is not valid fails the load. When you remove the package,
  the reconciler deletes the rows.
- In embedded use the list has no effect: call
  `subscribe_workflow_to_reactor`.

See
[Subscribe a workflow to a reactor](../../how-to/embed/subscribe-workflow-to-reactor/#in-a-package).

### Delivery Modes

The `#[workflow]` macro generates different code for each build mode:

| Mode | Feature Flag | Behavior |
|---|---|---|
| **Embedded** | (default) | The macro emits `inventory::submit!` entries for the workflow and each task. At startup, `cloacina::Runtime::seed_from_inventory()` reads those entries and fills the runtime registry. No `ctor` dependency is necessary. |
| **Packaged** | the `packaged` feature of the package crate. The compiler adds this feature to the `Cargo.toml` of the package. | The macro emits the code for a `.cloacina` package. Put the [`cloacina_workflow_plugin::package!()`](../package-shell-macro/) shell at the root of the library crate. At run time, the reconciler loads the workflow. |

### Compile-Time Validation

The workflow macro does these checks at compile time:

- **Duplicate task IDs**: Two `#[task]` functions of the module with the same ID (an explicit `id`, or the function name when there is none) are a compile error. The error names both functions.
- **Missing dependencies**: A dependency on a task ID that is not in the workflow is a compile error. The error suggests similar task names.
- **Cycle detection**: A circular dependency (for example, A depends on B and B depends on A) is a compile error.
- **Node ID conflicts**: A `constructor!(id = ...)` node with the same ID as another node is a compile error.

The macro skips the dependency and cycle checks in one package only: the package `cloacina` itself, an exact match on `CARGO_PKG_NAME`. Its own tests define tasks across modules. Every other crate gets both checks, whatever its name.

## #[trigger]

Put `#[trigger]` on a function to declare a trigger. A trigger fires a workflow on a schedule or on a condition. There are two modes: custom poll triggers and cron triggers.

### Custom Poll Trigger

The function body is the poll code. The trigger calls it at each `poll_interval`.

- In the daemon and in embedded use, the poll runs in the process that loaded the package.
- On a server, the poll runs on an agent of the tenant of the package. The agent answers fire or skip. See [Poll triggers on agents](../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents).
- On an agent, each poll runs in a worker process. A static of the package lives as long as that worker.
- The agent keeps the worker warm between polls of the same build. The agent flag `--warm-worker-idle-seconds` sets the maximum idle time. The default is 60.

```rust
use cloacina::{trigger, Context, TriggerError, TriggerResult};

#[trigger(on = "inbox_processor", poll_interval = "5s")]
pub async fn check_inbox() -> Result<TriggerResult, TriggerError> {
    if has_new_messages().await? {
        let mut context = Context::new();
        context.insert("source", serde_json::json!("inbox")).ok();
        Ok(TriggerResult::Fire(Some(context)))
    } else {
        Ok(TriggerResult::Skip)
    }
}
```

### Cron Trigger

The cron expression gives the schedule. The macro uses the function name and ignores the function body.

```rust
#[trigger(on = "daily_report", cron = "0 2 * * *", timezone = "America/New_York")]
pub async fn nightly_report() {}
```

### Attributes

| Attribute | Type | Required | Default | Description |
|---|---|---|---|---|
| `on` | string literal | yes | -- | The name of the workflow that the trigger fires. |
| `poll_interval` | string literal | exactly one of `poll_interval` / `cron` | -- | The poll interval. Format: `100ms`, `5s`, `2m`, `1h`. |
| `cron` | string literal | exactly one of `poll_interval` / `cron` | -- | The cron expression: 5 to 7 fields (minute hour day month weekday, then an optional year and seconds). The macro checks it at compile time. |
| `timezone` | string literal | no | `"UTC"` | The IANA timezone of the cron expression, for example `"America/New_York"`. It applies only to cron triggers. A packaged cron trigger registers its schedule in this timezone. |
| `catchup` | string literal | no | not declared | The catch-up policy of the cron schedule: `"skip"` or `"run_all"`. Another value is a compile error. `catchup` with `poll_interval` is a compile error. If it is not declared, a new schedule gets `skip`, and an existing schedule keeps its policy. See [missed fire times](../../explanation/engine/cron-scheduling/#missed-execution-handling). |
| `max_active_runs` | integer literal | no | not declared | The maximum number of active runs of the cron schedule, 1 or more. At the limit, the scheduler starts no new run, and the schedule stays due. `0` is a compile error. `max_active_runs` with `poll_interval` is a compile error. If it is not declared, a `run_all` schedule runs one fire time at a time, and a `skip` schedule has no limit. See [a limit on active runs](../../explanation/engine/cron-scheduling/#a-limit-on-active-runs). |
| `allow_concurrent` | boolean | no | `false` | If `true`, two or more firings can run at the same time. |
| `name` | string literal | no | function name | The trigger name. Registration and schedule records use it. |

The macro accepts only these eight keys. An unknown key is a compile
error. The error lists the valid keys (`on, poll_interval, cron, timezone,
catchup, max_active_runs, allow_concurrent, name`).

This schedule runs each missed hour, oldest first, four at a time:

```rust
#[trigger(
    on = "build_hourly_table",
    cron = "0 * * * *",
    catchup = "run_all",
    max_active_runs = 4
)]
fn hourly_table() {}
```

**Validation rules:**

- Always set `on`.
- Set exactly one of `poll_interval` or `cron`. Both, or neither, is a compile error.
- A cron expression must have 5 to 7 fields. Each field can contain only `0-9`, `,`, `-`, `*` and `/`.
- A poll interval must have one of the unit suffixes `ms`, `s`, `m` or `h`.

No macro attribute binds a workflow to a **reactor**. A reactor
subscription is a run-time call:
`runner.subscribe_workflow_to_reactor(reactor, workflow, tenant, predicate)`.
See [Subscribe a workflow to a reactor](../../how-to/embed/subscribe-workflow-to-reactor/).

### Poll Interval Format

| Suffix | Unit | Example |
|---|---|---|
| `ms` | Milliseconds | `100ms` |
| `s` | Seconds | `5s` |
| `m` | Minutes | `2m` |
| `h` | Hours | `1h` |

## Computation-graph macros

Two more attribute macros declare Cloacina **computation graphs**. A
graph runs a DAG of nodes when new data arrives from upstream. This
section gives a summary. The
[Computation Graph Reference](../computation-graphs/) gives the
attributes, the generated code and the behavior in each build mode.

| Macro | Applied to | Purpose |
|---|---|---|
| `#[reactor]` | a unit struct | Declares a named reactor: the accumulator sources that it reads and a `criteria = when_any(...) \| when_all(...)` firing rule. The rule reads only the accumulators it lists. A graph binds to it by its name. |
| `#[computation_graph]` | a `mod` of async node functions | Compiles the node functions of the module into one async graph function. It declares the topology. With `trigger = reactor("name")`, it subscribes the graph to a reactor. |

A workflow task can run a trigger-less computation graph with the
`#[task]` attribute `invokes = computation_graph("name")`. See the
[`#[task]` attributes](#attributes) above. The
[Computation Graph Reference](../computation-graphs/) gives these items:

- the full macro syntax
- the accumulator macros: `#[passthrough_accumulator]`,
  `#[stream_accumulator]`, `#[batch_accumulator]`,
  `#[polling_accumulator]` and `#[state_accumulator]`
- the rules for node functions
- the runtime types

`#[reactor(from = "...", constructor = "...")]` names a WASM reactor
constructor. It works only in an embedded build. In a packaged build, `from`
and `constructor` are a compile error; a packaged reactor fires on its
`criteria`.

## Code Fingerprinting

Each `#[task]` function has a code fingerprint. The fingerprint is a 16-character hexadecimal hash that the macro calculates at compile time. It shows when the code of a task changes.

The hash is SHA-256, and the fingerprint is the first 8 bytes of the digest. The input is text: the line `cloacina-task-fingerprint-v1`, then each part as `<tag> <byte length>`, a new line, the part's token text and a new line. The parts come in the order of the list below, with the tags `param`, `return`, `body` and `async` (`true` or `false`). The hash does not depend on the Rust release.

### What Is Hashed

The fingerprint includes:

1. **Function parameters**: each typed parameter, with its name and its type
2. **Return type**
3. **Function body**: the full token stream of the block
4. **Async mark**: if the function is `async` or not

### What Is NOT Hashed

- The function name
- The attributes, for example the retry policy, the dependencies and the doc comments
- Comments and whitespace in the body
- Items outside the function body

### When Fingerprints Change

The fingerprint changes when:

- The function body changes
- The function signature changes: a parameter name, a parameter type or the return type
- The function changes from sync to async, or from async to sync

The fingerprint does NOT change when:

- Only the task attributes change, for example `retry_attempts`
- Only the function name changes
- Only the comments change

### Usage

The generated struct gives the fingerprint:

```rust
// Static method
let fp = MyTaskTask::code_fingerprint();

// Through the Task trait
let task = my_task_task();
let fp = task.code_fingerprint(); // Returns Option<String>
```

### Workflow fingerprint and version

`#[workflow]` also calculates a 16-character fingerprint of its module. The input has the same encoding. It starts with the line `cloacina-workflow-fingerprint-v1` and the part `name` (the workflow name). Then it has one part `item` for each item of the module, as token text. The workflow version uses the task fingerprints. See [Workflow Versioning](../../explanation/engine/workflow-versioning/).

## See Also

- [Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/): how the scheduler reads cron triggers
- [Errors Reference](../errors/): the `TaskError` and `TriggerError` variants
- [cloacina-testing API](../testing-crate/): how to test tasks without a database
