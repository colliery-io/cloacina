---
title: "Context"
description: "How a context moves between tasks, how the contexts of several dependencies merge, why keys are not namespaced, and why a context must stay small"
sidebar:
  order: 2
  label: "Context"
---

A context carries data between the tasks of an execution. It is a map of string
keys to JSON values, saved in the database after each task.

## How a task gets its context

When the executor builds the input of a task
(`crates/cloacina/src/executor/context_builder.rs`):

- **A task with no dependencies** gets the first context of the execution, the
  one the caller passed.
- **A task with dependencies** gets the merge of the saved output contexts of
  its direct dependencies, not the first context. Values from further upstream
  reach it through its dependencies, whose outputs hold what they received.

The executor saves the returned context as the output of the task before it
marks the task `Completed`. On the agent fleet the context travels in the work
packet and back with the result; the server saves it.

A dependency context that does not parse fails the task (`ContextLoadFailed`).
The task never runs on a partial context.

## How contexts merge

When two dependencies set the same key, the values are merged by kind:

| Existing value | New value | Result |
|---|---|---|
| Object | Object | Merged key by key, with the same rules at each level |
| Array | Array | The existing items, then each new item not already in the list |
| Anything else | | The new value |

The dependency contexts merge in the order the task lists them in
`dependencies`, so for a scalar key the dependency listed last wins, on each
run and on each database backend. For `dependencies = ["extract", "enrich"]`,
a key that both set gets the value of `enrich`.

The merge does not know which task changed a key. The output of a dependency
also holds the keys that it received and left alone. So if `extract` changes a
key that both received, and `enrich` does not, the old value from `enrich`
wins. Tasks that run in parallel should each write their own keys.

[Trigger rules](../trigger-rules/) with a `context_value` condition read the
same merge: the rule and the task it gates see one value for each key.

## The attempt number

The executor writes one key of its own into each input context, after the
merge: `task_attempt` (`cloacina_workflow::TASK_ATTEMPT_KEY`), `1` for the
first run and `2` for the first retry. It replaces a value that an upstream
task or the caller put under that key. The in-process and fleet executors build
it with the same code. The executor removes it from the context the task
returns, before the size check and the save, so a later task never sees the
attempt of an earlier one. Read it with `context.attempt()` in Rust
(`Option<u32>`) and `context.attempt` in Python.

## Why keys are not namespaced

Cloacina does not prefix keys with the task name. Tasks that mean to share data
must agree on key names whatever the scheme, so a prefix would not remove the
need to coordinate; it would only add a rule to learn. A plain map with a fixed
merge rule is easier to reason about. Name keys so that two tasks do not write
the same key by accident, for example `validation.status` and
`processing.result`, and write down which keys each task reads and writes.

## Keep a context small

One full copy of the JSON is saved for each completed task, and on the agent
fleet the whole context travels to the agent and back. A large value is
carried by every later task of the execution.

A context is for small values and references. For large data, write the data to
storage in the task (a file on a shared volume, an object store, a table), put
the reference in the context (a path, a URI, a row id), and read the data in the
task that needs it. Cloacina has no artifact store; the task uses its own client.

### Context size limits

The size of a context is the byte length of its JSON text. Two limits apply:

| Limit | Default | Effect |
|---|---|---|
| Warning | 1 MiB | A warn log with the task, the size and the largest top-level keys. The task is not affected. |
| Hard limit | 16 MiB | The task fails. |

`0` turns a limit off. On a server the limits apply to every tenant. For the
settings, see the [configuration reference](../../../reference/configuration/).

The size is checked at two points:

- **The output context of a task**, where it is saved. For a task on an agent
  the check is on the server, after the agent reports.
- **The input context of a task**, after the merge and before the task runs or
  goes into a work packet. Two contexts under the limit can merge into one over
  it.

A task over the hard limit fails with an error that names the size, the limit
and up to five of the largest top-level keys. It is not retried, whatever its
retry policy says, because the next attempt would build the same context. The
context is not saved, and the execution fails as for any failed task. The
[metrics](../../../reference/metrics-catalog/) and the task list of the
[HTTP API](../../../reference/http-api/) show where a context grew.

## See also

- [Context](../../primitives/workflows/context/): the primitive and its API.
- [Trigger rules](../trigger-rules/): conditions on context values.
