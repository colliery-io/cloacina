---
title: "Task Decorator"
description: "Define workflow tasks with the @task decorator"
sidebar:
  order: 50
---

The `@task` decorator defines one task of a workflow. Tasks are the parts
from which you make a Cloaca workflow.

```python
import cloaca

with cloaca.WorkflowBuilder("my_workflow") as builder:
    @cloaca.task(dependencies=["fetch"], retry_attempts=3)
    def my_task(context):
        context.set("result", "done")
        return context
```

The decorator registers the task in the current workflow context. In your
own process, a `with cloaca.WorkflowBuilder(...)` block gives that context.
In a packaged workflow, the package loader gives it. If there is no workflow
context, the decorator raises `ValueError`. The decorator gives back the
function without a change.

## Decorator parameters

All parameters are keyword-only and optional. Most are the Python form of
an attribute of the Rust [`#[task]`](../../macros/) macro.

| Parameter | Meaning |
|-----------|---------|
| `id` (str) | The identifier of the task in the workflow. The default is the name of the function. |
| `dependencies` (list) | The tasks that must complete before this task runs: task ID strings or task functions. |
| `retry` (RetryPolicy) | A retry policy object. With `retry`, a `retry_*` parameter raises `ValueError`. The default is the policy that the `retry_*` defaults give. |
| `retry_attempts` (int) | The maximum number of attempts, the first attempt included. `3` gives the first attempt and two retries. `1` gives no retry. The default is `3`. |
| `retry_backoff` (str) | `"fixed"`, `"linear"` or `"exponential"`. Another value raises `ValueError`. The default is `"exponential"`. |
| `retry_delay_ms` (int) | The first delay between retries, in milliseconds. The default is `1000`. |
| `retry_max_delay_ms` (int) | The maximum delay between retries, in milliseconds. The default is `60000`. |
| `retry_condition` (str) | `"never"`, `"transient"` or `"all"`. Another value raises `ValueError`. The default is `"all"`. See [Conditional Retries](../../../how-to/embed/conditional-retries/). |
| `retry_jitter` (bool) | If `True`, each retry delay changes by a random factor from 0.75 to 1.25. The default is `True`. |
| `timeout_seconds` (int) | The time limit of the task, more than 0 (`0` raises `ValueError`). It replaces the limit of the executor for this task: `task_timeout_seconds` in process, or the server default on a fleet. On a fleet, the server maximum caps the value. The default is no limit of its own. |
| `pool` (str) | The [agent pool](../../../explanation/service/execution-agent-fleet/#agent-pools) of the task on a fleet. A task with no pool runs only on the pool `default`. The name has lowercase letters, digits and `-`, with a letter or a digit at the two ends, and 40 characters at most. Another name raises `ValueError`. |
| `cpu` (str or number) | The CPU request: `"500m"`, `"4"` or `4`. See [Pool and requests](#pool-and-requests). |
| `memory` (str or number) | The memory request and limit: `"512Mi"`, `"32Gi"` or a number of bytes. |
| `inline` (bool) | On a fleet, run the task in the agent process. The default is `False`. See [Inline tasks](#inline-tasks). |
| `priority` (int) | From 0 (the highest) to 10: the order of the task among the waiting tasks with the same workflow priority. The default is the priority of the workflow (`WorkflowBuilder.priority(n)`). Another value raises `ValueError`. See [Priority](../../../explanation/priority/). |
| `on_success`, `on_failure` (callable) | See [Task callbacks](#task-callbacks). |
| `invokes` (ComputationGraphBuilder) | A computation graph **with no trigger**. After the body succeeds, the engine runs the graph with the context of the task, and writes each terminal node result into the context under the name of the node. The `with ComputationGraphBuilder(...)` block must run before the decorator. If it did not, or if the graph has a reactor, the decorator raises `ValueError`. |
| `post_invocation` (callable) | Called with the context after the invoked graph completes. If it returns a `Context`, that context replaces the context of the task. Without `invokes=`, it raises `ValueError`. |
| `trigger_rules` (rule) | A condition for the task. See [Trigger rules](#trigger-rules). The default is to always run. |

## Pool and requests

`pool`, `cpu` and `memory` (for example `pool="large", cpu="4", memory="32Gi"`)
tell where a task runs on a fleet of agents, and how much room it needs
there. The in-process executor does not read them.

- The decorator checks the values when you call it. A bad pool name raises
  `ValueError`. A quantity that is not a Kubernetes quantity above zero
  (`"32GB"`, `"0"`, `-1`) also raises `ValueError`. A value that is not a
  string or a number raises `TypeError`.
- A quantity is a number (`"4"`, `"0.5"`), with no suffix, a decimal
  suffix (`m`, `k`, `M`, `G`, `T`) or a binary suffix (`Ki`, `Mi`,
  `Gi`, `Ti`). The decorator reads a Python number as its text, so
  `memory=1073741824` is that number of bytes.
- A memory request is also the memory limit of the task. The worker process
  of a Python task holds its own interpreter, and the interpreter and the
  imported modules count. A CPU request is not a limit.

The fleet page tells how the server
[places a task](../../../explanation/service/execution-agent-fleet/#how-a-task-is-placed),
the [limits of a worker](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits)
and [what a publish checks](../../../explanation/service/execution-agent-fleet/#what-a-publish-checks).

## Inline tasks

With `inline=True`, an agent runs the task in the agent process, not in a
worker process. There is no process start, no interpreter start and no new
import. The inline tasks of one agent share one interpreter and its modules.

An inline task has no memory limit, and the agent does not stop it. At its
time limit, the agent stops waiting, but the body continues to run. If an
inline task crashes, the agent and the tasks on it also stop. Its
`pool`, `cpu` and `memory` still count for placement. The in-process
executor does not read the parameter. See
[worker processes and limits](../../../explanation/service/execution-agent-fleet/#worker-processes-and-limits).

## Trigger rules

If the rule is false when the dependencies are complete, the task goes into
the **skipped** state, not the failed state, and its body does not run. Make
the rules with the `cloaca` functions:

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

Example: `trigger_rules=cloaca.context_value("do_audit", "Equals", True)`.
For the evaluation rules and the skip propagation, see
[Trigger rules](../../../explanation/engine/trigger-rules/).

## Document a task: `what:` / `why:`

The docstring of a task is its documentation. A `what:` or `why:` marker at
the start of a line sends the text after it into the `what` or `why` field of
the task. The markers ignore case. If the docstring has no markers, all of it
goes into `what`, and `why` is empty. Each part keeps its lines, without the
indent of the docstring, so it reads as markdown.

The compiler parses the docstrings when it builds the package, and stores
`what` and `why` with the build. A docstring that it cannot parse gives no
documentation, but the build does not fail.

The web UI shows each part as markdown. For the workflow doc, the graph doc
and Mermaid diagrams, see
[Write Package Docs for the Web UI](../../../how-to/service/document-a-package/).

## Task functions are synchronous

A task body is a usual (synchronous) function. The executor runs each body on
a blocking worker thread. The body must return the `Context`, or `None` to
keep the context that it got. The executor does not await an `async def`
body. Thus an async task fails, because its coroutine is not a `Context`.

To wait for an external condition without a concurrency slot, use a
[TaskHandle](#taskhandle) with `defer_until`, not `await`.

If the body raises an exception, the task fails. To record an error and
continue, catch it in the body.

## Task callbacks

`on_success(task_id: str, context: Context)` and
`on_failure(task_id: str, error: str, context: Context)` return `None`.
The engine calls `on_success` last, after the invoked graph and
`post_invocation`. It calls `on_failure` when the body raises an
exception, or when the invoked graph or `post_invocation` fails. An error in
a callback does not change the result of the task: the engine writes the
error to standard error, and the task continues.

## TaskHandle

A task can have a second parameter with the name `handle` or `task_handle`
(exactly these names). The decorator reads the signature, and the executor
then gives a `TaskHandle` to the task when it runs. The handle gives the
task control of its concurrency slot.

```python
@cloaca.task()
def wait_for_file(context, handle):
    handle.defer_until(lambda: os.path.exists("/data/input.csv"), poll_interval_ms=5000)
    return context
```

| Method | Result |
|--------|--------|
| `defer_until(condition, poll_interval_ms=1000)` | Releases the concurrency slot, so other tasks can use it. Calls `condition()` (returns `bool`) every `poll_interval_ms` milliseconds. When it returns `True`, claims a slot again and returns control to the task. If `condition()` raises an exception, the handle writes the error to standard error and polls again. Raises `ValueError` if the handle is already consumed, or if the deferral fails. |
| `is_slot_held()` | `True` if the handle has a concurrency slot now. Raises `ValueError` if the handle is already consumed. |

To call a task with a handle directly, outside the executor (in a test),
give `None` for the handle: `my_handle_task(ctx, None)`. Without a real
`TaskHandle`, the `defer_until` call fails, so a direct call tests only the
parts of the function that do not defer.

## See Also

- **[Context](../context/)**: the data that tasks share
- **[WorkflowBuilder](../workflow-builder/)**: put tasks into workflows
- **[DefaultRunner](../runner/)**: run the workflows that contain the tasks
- **[Task Deferral Architecture](../../../explanation/engine/task-deferral/)**: how slots and `defer_until` work
- **[Tutorial 08 - Task Deferral](../../../tutorials/embed/08-task-deferral/)**: a Rust walkthrough of the deferred-tasks example
