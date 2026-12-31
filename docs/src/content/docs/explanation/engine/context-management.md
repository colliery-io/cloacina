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

The executor saves the returned context as the output of the task. One database
transaction then links the context to the task and marks the task `Completed`,
if the executor still has the claim on the task. On the agent fleet the context travels in the work
packet and back with the result; the server saves it.

A dependency context that does not parse fails the task (`ContextLoadFailed`).
The task never runs on a partial context.

## How contexts merge

The output of a dependency holds the keys that the dependency changed, and also
the keys that it received and only passed on. When two dependencies have
different values for a key, the merge asks which task changed the key, and which
change is newer.

A change is newer than the other one when its branch contains the other change.
In this workflow, `split` sets `status` to `new`, and `extract` sets it to
`done`:

```mermaid
graph LR
  split --> extract --> check --> load
  split --> enrich --> load
```

`check` and `enrich` only pass `status` on. `load` gets `done`: `extract` read
the value of `split` before it changed it, and `enrich` never saw `done`. The
order of the dependencies of `load`, and the number of tasks in a branch, have
no effect on this.

| What the branches did with the key | What the next task gets |
|---|---|
| One changed it, the other passed it on | The changed value |
| Each changed it | The value of the dependency listed last in `dependencies` |
| Each changed it, and each value is a list | The items of the lists in the order of `dependencies`, each item one time |
| One removed it, the other passed it on | No key |
| One removed it, the other changed it | The dependency listed last decides |
| One removed it, a later task of that branch set it again | The new value |
| One returned a new context without it, the other passed it on | The value: a missing key is not a removal |
| One set it to the value that it already had, the other changed it | The changed value: the same value is no change |

An object merges key by key, and the table applies to each key inside it. A key
that is missing inside an object is never a removal: the value of the other
branch stays.

Only a call of the context API removes a key: `context.remove(key)`, and
`del context[key]` in Python.

A dependency that saved no context, because it failed or was skipped, adds no
keys and removes none. The task after it does not know the changes before it.

A float that differs by at most 4 steps in its last binary place is the same
value.

### What a task saves about its changes

With its context, each completed task saves the names of the keys that it
changed, removed or did not return, and the names of its dependencies. It saves
no values. The names are in the JSON object of `task_executions.task_configuration`,
under `context_writes`. The merge reads them only when two dependencies differ.

The merge cannot use this data when a server of 0.15 or earlier completed one of
the tasks, or when the data is damaged. Then the dependency listed last wins and
lists join, with no regard to who changed the key. The run goes on, and the
server logs a warning with the name of the task.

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
need to coordinate; it would only add a rule to learn. Name keys so that two tasks do not write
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
