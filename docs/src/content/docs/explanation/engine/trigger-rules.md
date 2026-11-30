---
title: "Trigger Rules"
description: "How trigger rules decide whether a task runs once its dependencies are done, how a skip spreads, and how rules meet retries"
sidebar:
  order: 3
---

A trigger rule decides **whether** a task runs, after its dependencies decide
**when**:

- Dependencies answer "what must finish before I can run?"
- The trigger rule answers "given what happened upstream, should I run?"

This makes fallback tasks, branches on run-time data, and cleanup tasks
possible. The syntax tables are in the [macro reference](../../../reference/macros/)
and, for Python, the [task reference](../../../reference/python-api/task/).

## The default

A task with no `trigger_rules` gets `Always`. It runs once every dependency has
reached a terminal state: `Completed`, `Failed` or `Skipped`. So with `Always`,
a task runs after a dependency that failed. When a task must run only after its
dependency succeeds, say so with `task_success(...)`.

## Conditions and combinators

A rule is built from conditions:

- **Task status**: `task_success("id")`, `task_failed("id")`,
  `task_skipped("id")`. Each terminal state makes exactly one of the three true.
- **Context value**: `context_value("key", operator, value)`, with `equals`,
  `not_equals`, `greater_than`, `less_than`, `contains`, `not_contains`, `exists`
  and `not_exists`. Numbers compare as 64-bit floats; `contains` works on strings
  and on arrays.

Combinators join them: `all(...)` (and), `any(...)` (or) and `none(...)` (none is
true). They nest. `all` stops at the first false condition and `any` at the first
true one. A single condition with no combinator is wrapped in `all(...)`.

```rust
trigger_rules = all(
    task_success("fetch"),
    any(
        context_value("mode", equals, "fast"),
        context_value("priority", greater_than, 5)
    )
)
```

A task status condition names a task of the same workflow, by its short name
(`"fetch"`) or by its full name (`tenant::package::workflow::task`). A short
name is the task of that name in the workflow of the task the rule gates. A full
name of the same package and workflow is that task in the tenant the workflow
runs in, so a packaged workflow keeps its rules on each tenant that loads it. A
rule that names a task the workflow does not have is refused when the workflow
is built or its package is loaded.

## When a rule is evaluated

On each pass, the scheduler loop takes each pending task of an execution:

1. When every dependency is in a terminal state, it evaluates the rule.
2. True: the task is marked `Ready`.
3. False: the task is marked `Skipped`, with the reason
   `Trigger rules not satisfied`.

A `context_value` condition reads the context of the dependencies:

- No dependencies: the first context of the execution.
- One dependency: the saved context of that task.
- Several dependencies: the saved contexts in the declared order of the
  dependencies, a later value replacing an earlier one for the same key.

This is not the same merge as the input context the task then gets, which merges
objects and arrays deeply and has no defined order (see
[How contexts merge](../context-management/#how-contexts-merge)). Keep the keys a
rule reads free of conflicts between dependencies.

## How a skip spreads

`Skipped` is terminal, so the tasks below a skipped task are evaluated. A
condition such as `task_success("skipped_task")` is false for them, so they are
skipped too, unless their rule handles the skip (`task_skipped(...)`, or an
`any(...)` with another path). A skip in the middle of a chain therefore skips
the rest of the chain by default. A task with `Always` below a skipped task still
runs.

## Rules and retries

`task_failed` becomes true only after the last retry. While a task waits for a
retry it is not in a terminal state, so the tasks below it stay pending and
their rules are not evaluated. When the retries run out the task becomes
`Failed`, the tasks below it are unblocked, and `task_failed("that_task")` is
true.

## Patterns

- **Fallback**: `task_failed("primary")` on a backup task. Have both write the
  same key, so the tasks below do not care which ran.
- **Branch**: `context_value` conditions on sibling tasks, with rules that
  exclude each other. Check the boundary values so that one branch runs.
- **Join after a branch**: `any(task_success("a"), task_success("b"))`.
- **Alert when all paths failed**: `all(task_failed("a"), task_failed("b"))`.
- **Cleanup that always runs**: `Always`, or
  `any(task_success("x"), task_failed("x"), task_skipped("x"))`.

A trigger rule does not replace a dependency. The dependency sets the order; the
rule adds a condition on top of it.

## Tracing an evaluation

With `RUST_LOG=cloacina=debug`, the scheduler logs each condition and the result:

```text
Trigger rule evaluation: All(2 conditions) (task: high_quality_processing)
  └─ Condition 1: TaskSuccess { task_name: "process_data" } -> true
  └─ Condition 2: ContextValue { key: "data_quality_score", ... } -> true
Trigger rule result: All -> true (all conditions passed)
```

## See also

- [Tutorial 04: Error handling](../../../tutorials/embed/04-error-handling/):
  fallbacks and branches step by step.
- [Macro reference](../../../reference/macros/): the full `trigger_rules` syntax.
