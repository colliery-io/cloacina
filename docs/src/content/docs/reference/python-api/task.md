---
title: "Task Decorator"
description: "Define workflow tasks with the @task decorator"
sidebar:
  order: 50
---

The `@task` decorator defines one task of a workflow. Tasks are the parts
from which you make a Cloaca workflow.

## Basic Usage

```python
import cloaca

with cloaca.WorkflowBuilder("my_workflow") as builder:
    @cloaca.task()
    def my_task(context):
        """Example task that processes data."""
        context.set("result", "Task completed successfully")
        return context
```

The decorator registers the task in the current workflow context. In your
own process, a `with cloaca.WorkflowBuilder(...)` block gives that context.
In a packaged workflow, the package loader gives it. If there is no workflow
context, the decorator raises `ValueError`. The decorator gives back the
function without a change.

## Decorator Parameters

All parameters are keyword-only and optional
(`crates/cloacina-python/src/task.rs`):

- `id` (str): The identifier of the task in the workflow. The default is the name of the decorated function.
- `dependencies` (list): The tasks that must complete before this task runs. Each item is a task ID string or a task function.
- `retry` (RetryPolicy): A retry policy object. If you set `retry`, you cannot also set a `retry_*` parameter: that raises `ValueError`.
- `retry_attempts` (int): The number of retry attempts after a failure.
- `retry_backoff` (str): The backoff strategy: `"fixed"`, `"linear"` or `"exponential"`. Another value raises `ValueError`.
- `retry_delay_ms` (int): The first delay between retries, in milliseconds.
- `retry_max_delay_ms` (int): The maximum delay between retries, in milliseconds.
- `retry_condition` (str): When to retry: `"never"`, `"transient"` or `"all"`. Another value raises `ValueError`.
- `retry_jitter` (bool): Add a random jitter to the retry delays.
- `timeout_seconds` (int): The time limit of the task, in seconds, more than 0. `0` raises `ValueError`. If you set it, it replaces the limit of the executor for this task: `task_timeout_seconds` in process, or the server default on a fleet of agents. On a fleet, the server maximum caps the value. The default is no limit of its own. This is the Python form of Rust's `#[task(timeout_seconds = …)]`.
- `pool` (str): The [agent pool](../../../explanation/service/execution-agent-fleet/#agent-pools) in which the task runs on a fleet of agents. A task with a pool runs only on an agent of that pool. A task with no pool runs only on the pool `default`. The name has lowercase letters, digits and `-`, with a letter or a digit at the two ends, and 40 characters at most. Another name raises `ValueError`. This is the Python form of Rust's `#[task(pool = …)]`.
- `cpu` (str or number): The CPU request, a Kubernetes quantity above zero: `"500m"`, `"4"` or the number `4`. See [Pool and requests](#pool-and-requests).
- `memory` (str or number): The memory request, a Kubernetes quantity above zero: `"512Mi"`, `"32Gi"` or a number of bytes. On a fleet, the agent stops the task if the task uses more.
- `inline` (bool): On a fleet of agents, run the task in the agent process, not in its own worker process. Use this for a task that is short, uses little memory and runs frequently. See [Inline tasks](#inline-tasks). The default is `False`. This is the Python form of Rust's `#[task(inline = …)]`.
- `priority` (int): The priority of the task, from 0 (the highest) to 10. It sets the order of the task among the waiting tasks with the same workflow priority. The default is the priority of the workflow of the task. A value outside 0 to 10 raises `ValueError`. To set the priority of the workflow, use `WorkflowBuilder.priority(n)`. See [Priority](../../../explanation/priority/).
- `on_success` (callable): A function that the engine calls when the task succeeds.
- `on_failure` (callable): A function that the engine calls when the task fails.
- `invokes` (ComputationGraphBuilder): A computation graph **with no trigger** that the task invokes. After the task body succeeds, the engine runs the graph with the context of the task. The engine writes each terminal node result into the context, under the name of the node. The `with ComputationGraphBuilder(...)` block of the graph must run before the decorator. If it did not, or if the graph has a reactor, the decorator raises `ValueError`. This is the Python form of Rust's `#[task(invokes = …)]`.
- `post_invocation` (callable): A function that the engine calls after the invoked graph completes. It gets the context. If it returns a `Context`, that context replaces the context of the task. It needs `invokes=`; alone, it raises `ValueError`.
- `trigger_rules` (rule): A condition for the task. If the dependencies are complete and the rule is false, the task goes into the `Skipped` state. Its body does not run. This is the Python form of Rust's `#[task(trigger_rules = …)]`. The default is to always run.

## Pool and requests

`pool`, `cpu` and `memory` tell where a task runs on a
[fleet of agents](../../../explanation/service/execution-agent-fleet/#how-a-task-is-placed),
and how much space it needs there. All three are optional.

```python
@cloaca.task(pool="large", cpu="4", memory="32Gi")
def load_history(context):
    return context

@cloaca.task(memory="512Mi")
def summarize(context):
    return context
```

- The decorator checks the values when you call it. A bad pool name raises
  `ValueError`. A quantity that is not a Kubernetes quantity above zero
  (`"32GB"`, `"0"`, `-1`) also raises `ValueError`. A value that is not a
  string or a number raises `TypeError`.
- A quantity has one of the Kubernetes forms. It is a number with no suffix
  (`"4"`, `"0.5"`), or a number with a decimal suffix (`m`, `k`, `M`, `G`,
  `T`) or a binary suffix (`Ki`, `Mi`, `Gi`, `Ti`). The decorator reads a Python number as its text.
  Thus `memory=1073741824` is that number of bytes.
- **The server uses a request for placement.** The server adds the requests
  of the tasks that run on each agent. It sends a task to an agent where its
  request still fits.
- **A memory request is also the limit of the task.** On an agent, a task runs
  in its own worker process, with its own Python interpreter. If a task asks
  for `2Gi` and uses more, the agent stops it. The task fails with
  `task exceeded its memory limit of 2Gi`, and the other tasks on the agent
  continue.
- The interpreter and the imported modules are part of the memory of the
  task. Ask for the memory that the task needs at its peak. A CPU request is
  not a limit. See
  [worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).
- A task with no request gets the share of one slot of its agent. This share
  is the memory that the agent gives to tasks, divided by its maximum
  concurrency. That share is also its memory limit.
- When you publish a package, the server checks each task. A task can name a
  pool that the tenant does not have. A task can also ask for more than one
  agent of its pool can hold. In these two cases, the package fails with an
  error that names the task. See
  [what a publish checks](../../../explanation/service/execution-agent-fleet/#what-a-publish-checks).
- The in-process executor does not read these parameters. They have an effect
  only when tasks run on a fleet.

## Inline tasks

On a fleet of agents, a task runs in a worker process. A new worker starts a
Python interpreter, unpacks the package and imports its module. A
[warm worker](../../../explanation/service/execution-agent-fleet/#warm-workers)
that ran a task of the same package version and tenant before did that work
already. With `inline=True`, the agent runs the task in the agent process.

```python
@cloaca.task(inline=True)
def stamp(context):
    return context
```

- An inline task does not start a process or an interpreter, and does not
  import the package again. The agent imports a package one time and keeps it.
- An inline task has no memory limit, and the agent does not stop it. At its
  time limit, the agent stops waiting for it, but the body continues to run.
  If an inline task crashes, the agent and the tasks on it also stop.
- The inline tasks of one agent share one interpreter and its imported modules.
- The `pool`, `cpu` and `memory` of an inline task still count for placement.
- The default is `False`: a task runs in a worker process if it does not set
  `inline=True`.
- The in-process executor does not read the parameter.

See [worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).

## Trigger rules

The `trigger_rules` of a task tell whether the task runs after its
dependencies are complete. If the rule is false, the task goes into the
**skipped** state, not the failed state. The skip goes on to the downstream tasks, as for each other branch
that does not run.

Make the rules with the `cloaca` functions:

| Function | Meaning |
|---|---|
| `cloaca.always()` | Always run (the default). |
| `cloaca.task_success(name)` / `task_failed(name)` / `task_skipped(name)` | Run on the outcome of an upstream task. |
| `cloaca.context_value(key, op, value)` | Run on a context value. |
| `cloaca.all_of(*rules)` / `any_of(*rules)` / `none_of(*rules)` | Combine conditions. |

The `op` of `context_value` is one of `"Equals"`, `"NotEquals"`,
`"GreaterThan"`, `"LessThan"`, `"Contains"`, `"NotContains"`, `"Exists"` and
`"NotExists"`. The function ignores case and underscores in `op`. It also
accepts `==`, `eq`, `!=`, `ne`, `>`, `gt`, `<` and `lt`. Another value raises
`ValueError`.

```python
@cloaca.task(
    dependencies=["poll"],
    trigger_rules=cloaca.context_value("do_audit", "Equals", True),
)
def audit(context):
    # Runs only if the upstream task set do_audit = True; if not, Skipped.
    return context
```

For the evaluation rules and the skip propagation, see
[Trigger rules](../../../explanation/engine/trigger-rules/).

## Document a task: `what:` / `why:`

The docstring of a task is its documentation. A `what:` or `why:` marker at
the start of a line sends the text after it into the `what` or `why` field of
the task. The markers ignore case. If the docstring has no markers, all of it
goes into `what`, and `why` is empty.

```python
@cloaca.task(id="extract")
def extract(context):
    """
    what: pulls rows from the source
    why: the rest of the graph needs them staged
    """
    return context
```

The compiler parses the docstrings from the package source when it builds the
package (`crates/cloacina-compiler/src/doc_parse.rs`). It stores `what` and
`why` with the build. A docstring that the compiler cannot parse gives no
documentation, but the build does not fail.

## Example with Dependencies

```python
with cloaca.WorkflowBuilder("data_workflow") as builder:
    @cloaca.task()
    def fetch_data(context):
        """Fetch raw data from source."""
        data = {"raw_data": [1, 2, 3, 4, 5]}
        context.set("raw_data", data)
        return context

    @cloaca.task(dependencies=["fetch_data"])
    def process_data(context):
        """Process the fetched data."""
        raw_data = context.get("raw_data")
        processed = {"processed_data": [x * 2 for x in raw_data["raw_data"]]}
        context.set("processed_data", processed)
        return context
```

## Task Functions Are Synchronous

A task body is a usual (synchronous) function. The executor runs each body on
a blocking worker thread. The body must return the `Context`, or `None` to
keep the context that it got. The executor does not await an `async def`
body. Thus an async task fails, because its coroutine is not a `Context`
(`crates/cloacina-python/src/task.rs`).

To wait for an external condition without a concurrency slot, use a
[TaskHandle](#taskhandle) with `defer_until`, not `await`.

## Error Handling

If the body raises an exception, the task fails. To record an error and
continue, catch it in the body:

```python
@cloaca.task()
def safe_task(context):
    """Task with error handling."""
    try:
        result = risky_operation()
        context.set("success", True)
        context.set("result", result)
    except Exception as e:
        context.set("success", False)
        context.set("error", str(e))

    return context
```

## Task Callbacks

Use the `on_success` and `on_failure` callbacks for monitoring, alerts or
cleanup.

### Callback Signatures

```python
def on_success_callback(task_id: str, context: Context) -> None:
    """The engine calls this when the task succeeds."""
    pass

def on_failure_callback(task_id: str, error: str, context: Context) -> None:
    """The engine calls this when the task fails."""
    pass
```

The engine calls `on_success` last, after the invoked graph and
`post_invocation`. The engine calls `on_failure` when the body raises an
exception. It also calls `on_failure` when the invoked graph or
`post_invocation` fails.

### Example with Callbacks

```python
import cloaca

def log_success(task_id, context):
    """Log that the task completed."""
    print(f"Task '{task_id}' completed successfully")

def alert_failure(task_id, error, context):
    """Send an alert when the task fails."""
    print(f"ALERT: Task '{task_id}' failed: {error}")

with cloaca.WorkflowBuilder("monitored_workflow") as builder:
    @cloaca.task(
        id="monitored_task",
        on_success=log_success,
        on_failure=alert_failure
    )
    def monitored_task(context):
        """Task with monitoring callbacks."""
        result = perform_operation()
        context.set("result", result)
        return context
```

### Callback Errors

An error in a callback does not change the result of the task. The engine
writes the error to standard error, and the task continues:

```python
def buggy_callback(task_id, context):
    raise Exception("Callback error!")  # The task does not fail

@cloaca.task(on_success=buggy_callback)
def resilient_task(context):
    """The task completes, also if the callback fails."""
    return context
```

### Common Callback Patterns

```python
# Alerts
def slack_alert(task_id, error, context):
    webhook_url = os.environ.get("SLACK_WEBHOOK")
    requests.post(webhook_url, json={
        "text": f"Task {task_id} failed: {error}"
    })

# Metrics
def record_metrics(task_id, context):
    duration = context.get("duration_ms", 0)
    statsd.timing(f"task.{task_id}.duration", duration)

# Cleanup
def cleanup_temp_files(task_id, error, context):
    temp_dir = context.get("temp_dir")
    if temp_dir and os.path.exists(temp_dir):
        shutil.rmtree(temp_dir)
```

## Context Usage

A task gets a [Context](../context/) object for its data:

```python
@cloaca.task()
def context_example(context):
    """Read and write the context."""
    # Get data from the previous tasks
    input_value = context.get("input_key", "default_value")

    result = input_value.upper()

    # Set the results for the next tasks
    context.set("output_key", result)
    context.set("processing_complete", True)

    return context
```

## Best Practices

### Idempotency

If possible, make a task idempotent. Then a retry is safe:

```python
@cloaca.task()
def idempotent_task(context):
    """A task that a retry does not break."""
    if context.get("already_processed"):
        return context

    result = perform_operation()

    context.set("result", result)
    context.set("already_processed", True)

    return context
```

### Clear Error Messages

Write errors that tell what is wrong:

```python
@cloaca.task()
def validation_task(context):
    """Task with clear validation."""
    data = context.get("data")

    if not data:
        context.set("error", "Required 'data' field is missing")
        context.set("valid", False)
        return context

    if not isinstance(data, dict):
        context.set("error", f"Expected dict, got {type(data).__name__}")
        context.set("valid", False)
        return context

    context.set("valid", True)
    return context
```

## TaskHandle

A task can have a second parameter with the name `handle` or `task_handle`.
This parameter gives the task control of its concurrency slot. When you
decorate the function, the decorator reads its signature. If the second
parameter has one of these names, the executor gives a `TaskHandle` to the
task when it runs.

### Request a TaskHandle

Add a second parameter with the name `handle` or `task_handle` to the task
function:

```python
@cloaca.task()
def wait_for_ready(context, handle):
    """A task that waits for an external condition."""
    def check_ready():
        # Return True when the task can continue
        return some_external_check()

    handle.defer_until(check_ready, poll_interval_ms=1000)

    context.set("ready", True)
    return context
```

The name must be exactly `handle` or `task_handle`. With a different name,
the executor does not give a handle.

### TaskHandle Methods

#### `defer_until(condition, poll_interval_ms=1000)`

Release the concurrency slot while the task polls an external condition.

**Parameters:**

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `condition` | `callable` | required | A function that returns `bool`. The handle calls it every `poll_interval_ms`. |
| `poll_interval_ms` | `int` | `1000` | The time between two calls of `condition`, in milliseconds. |

**Behavior:**

1. The handle releases the concurrency slot of the executor. Other tasks can use it.
2. The handle calls `condition()` every `poll_interval_ms` milliseconds.
3. When `condition()` returns `True`, the handle claims a slot again.
4. The handle returns control to the task.

If `condition()` raises an exception, the handle writes the error to standard
error and polls again.

**Raises:** `ValueError` if the handle is already consumed, or if the deferral fails.

```python
@cloaca.task()
def wait_for_file(context, handle):
    import os

    target = "/data/input.csv"

    handle.defer_until(
        lambda: os.path.exists(target),
        poll_interval_ms=5000,
    )

    context.set("file_path", target)
    return context
```

#### `is_slot_held()`

Tell whether the handle has a concurrency slot now.

**Returns:** `bool`

**Raises:** `ValueError` if the handle is already consumed.

### Tasks with and without a Handle

A workflow can have tasks with a handle and tasks without one:

```python
with cloaca.WorkflowBuilder("mixed_workflow") as builder:
    @cloaca.task()
    def normal_task(context):
        context.set("step_1", True)
        return context

    @cloaca.task(dependencies=["normal_task"])
    def deferred_task(context, handle):
        handle.defer_until(lambda: True, poll_interval_ms=10)
        context.set("step_2", True)
        return context
```

### Direct Calls (Testing)

To call a task with a handle directly, outside the executor, give `None` for
the handle:

```python
ctx = cloaca.Context()
result = my_handle_task(ctx, None)
```

Without a real `TaskHandle`, the `defer_until` call fails. Thus a direct call
tests only the parts of the function that do not defer.

## See Also

- **[Context](../context/)**: the data that tasks share
- **[WorkflowBuilder](../workflow-builder/)**: put tasks into workflows
- **[DefaultRunner](../runner/)**: run the workflows that contain the tasks
- **[Task Deferral Architecture](../../../explanation/engine/task-deferral/)**: how slots and `defer_until` work
- **[Tutorial 08 - Task Deferral](../../../tutorials/embed/08-task-deferral/)**: a Rust walkthrough of the deferred-tasks example
