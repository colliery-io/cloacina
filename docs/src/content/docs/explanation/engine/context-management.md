---
title: "Context"
description: "How a context moves between tasks, how the contexts of several dependencies merge, why keys are not namespaced, and why a context must stay small"
sidebar:
  order: 2
  label: "Context"
---

A context carries data between the tasks of an execution. It is a map of string
keys to JSON values, saved in the database after each task. This page explains
how a task gets its input context, how several upstream contexts merge, and the
limits on size.

## How a task gets its context

When the executor builds the input of a task
(`crates/cloacina/src/executor/context_builder.rs`):

- **A task with no dependencies** gets the first context of the execution, the
  one the caller passed.
- **A task with dependencies** gets the merge of the saved output contexts of its
  direct dependencies. It does not read the first context directly. Each
  dependency's output already holds what that dependency received, so values
  from further upstream (and from the first context) reach the task through its
  dependencies.

The task changes the context and returns it. The executor saves the result as
the output context of the task before it marks the task `Completed`. On the
agent fleet the input context goes to the agent in the work packet and the
output comes back with the result; the server saves it.

A dependency context that does not parse fails the task (`ContextLoadFailed`).
The task never runs on a partial context.

## How contexts merge

When two dependencies set the same key, the values are merged by kind:

| Existing value | New value | Result |
|---|---|---|
| Object | Object | Merged key by key, with the same rules at each level |
| Array | Array | The existing items, then each new item not already in the list |
| Anything else | | The new value |

So objects and arrays combine, and for a scalar one value wins. The dependency
contexts merge in the declared order of the dependencies: the order the task
lists them in `dependencies`. The "new value" comes from the later dependency
in that list. So for a scalar key that two dependencies set, the dependency
listed last wins, on each run and on each database backend. For
`dependencies = ["extract", "enrich"]`, a key that both set gets the value of
`enrich`.

[Trigger rules](../trigger-rules/) with a `context_value` condition read the
same merge: the rule and the task it gates see one value for each key.

## The attempt number

The executor writes one key of its own into each input context:
`task_attempt` (`cloacina_workflow::TASK_ATTEMPT_KEY`). Its value is the
attempt number of the task that runs: `1` for the first run, `2` for the first
retry. The executor writes it after the merge above. So it replaces a value
that an upstream task or the caller put under that key.

The executor in the process and the fleet executor build the input context
with the same code. So a task reads the same number in the process and on an
agent. On an agent, the number goes in the work packet.

The task cannot change the key. The executor removes it from the context that
the task returns, before the size check and the save. So the saved context of
a task and the output of an execution never hold it, and a later task never
sees the attempt of an earlier task. Read it with `context.attempt()` in Rust
(`Option<u32>`) and `context.attempt` in Python.

## Why keys are not namespaced

Cloacina does not prefix keys with the task name. Tasks that mean to share data
must agree on key names whatever the scheme, so a prefix would not remove the
need to coordinate; it would only add a rule to learn. A plain map with a fixed
merge rule is easier to reason about. Name keys so that two tasks do not write
the same key by accident, for example `validation.status` and
`processing.result`, and write down which keys each task reads and writes.

## Keep a context small

A context is JSON text. One full copy is saved for each completed task, each task
gets the merge of its dependencies, and on the agent fleet the whole context
travels to the agent and back. A large value is carried by every later task of
the execution.

A context is for small values and references. For large data, write the data to
storage in the task (a file on a shared volume, an object store, a table), put
the reference in the context (a path, a URI, a row id), and read the data in the
task that needs it. Cloacina has no artifact store; the task uses its own client.

### Context size limits

The size of a context is the byte length of its JSON text. Two limits apply:

| Limit | Default | Effect |
|---|---|---|
| Warning | 1 MiB | A warn log with the task, the size and the largest top-level keys; the metric `cloacina_context_size_warnings_total` counts it. The task is not affected. |
| Hard limit | 16 MiB | The task fails. |

`0` turns a limit off. On a server the limits apply to every tenant. The
settings are `--context-warn-bytes` and `--context-max-bytes` (and their
environment variables and `DefaultRunnerConfig` fields); see the
[configuration reference](../../../reference/configuration/).

The size is checked at two points:

- **The output context of a task**, where it is saved. The same code runs for a
  task in process and for a task on an agent; for an agent task the check is on
  the server, after the agent reports.
- **The input context of a task**, after the merge and before the task runs or
  goes into a work packet. Two contexts under the limit can merge into one over
  it.

A task over the hard limit fails with an error that names the size, the limit and
up to five of the largest top-level keys:

```text
Context too large: the result context of task 'public::etl::orders::load' is 20971632 bytes, over the limit of 16777216 bytes. Largest keys: rows (20971522 bytes), summary (64 bytes), run_date (12 bytes). Write large data to storage in the task and pass a reference in the context.
```

The task is not retried, whatever its retry policy says, because the next attempt
would build the same context. The context is not saved, and the execution fails
as for any failed task. The attempt counts in `cloacina_tasks_total` with
`reason="context_too_large"`. Each measured size goes to the histogram
`cloacina_context_size_bytes`, and the size of each saved output is returned as
`context_size_bytes` by `GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`,
which shows where a context grew.

## See also

- [Context](../../primitives/workflows/context/): the primitive and its API.
- [Trigger rules](../trigger-rules/): conditions on context values.
