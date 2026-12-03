---
title: "Error Reference"
description: "The common errors of the Cloacina framework, with their causes and fixes"
sidebar:
  order: 9
---

Each error type of the Cloacina framework implements the standard `Error`
trait through `thiserror`, and has structured variants that you can match.
The rustdoc gives each variant and its fields:

- [`cloacina::error`](https://docs.rs/cloacina/latest/cloacina/error/): `ContextError`, `ValidationError`, `ExecutorError`, `RegistrationError`, `WorkflowError`, `SubgraphError`, and the re-exports `TaskError` and `CheckpointError`.
- [`cloacina::executor::WorkflowExecutionError`](https://docs.rs/cloacina/latest/cloacina/executor/enum.WorkflowExecutionError.html), [`cloacina::trigger::TriggerError`](https://docs.rs/cloacina/latest/cloacina/trigger/enum.TriggerError.html) and [`cloacina::cron_evaluator::CronError`](https://docs.rs/cloacina/latest/cloacina/cron_evaluator/enum.CronError.html).
- [`cloacina_workflow`](https://docs.rs/cloacina-workflow/latest/cloacina_workflow/): the `TaskError`, `ContextError` and `TriggerError` that a `#[task]` or `#[trigger]` function returns.

## Common errors

| Error | Cause | Fix |
|---|---|---|
| `ContextError::KeyNotFound` | A task reads a key that no earlier task set. | Examine the task order and the dependencies. |
| `ContextError::TypeMismatch` | A task inserted the value as one type, and another task reads it as a different type. | Use the same type on both sides. |
| `ContextError::KeyExists` | The task calls `insert` for a key that exists. | Use `update`. |
| `TaskError::ExecutionFailed` | The `#[task]` function returned `Err`. | Read `message` for the original error. |
| `TaskError::Timeout`, `ExecutorError::TaskTimeout` | The task ran longer than `task_timeout`. | Increase `task_timeout` in `DefaultRunnerConfig`, or make the task faster. |
| `TaskError::DependencyNotSatisfied` | A dependency task failed, or the runner skipped it. | Fix the dependency task. |
| `TaskError::TriggerRuleFailed` | The `trigger_rules` attribute of the task is false at run time. | Examine the rule and the context values that it reads. |
| `ValidationError::CyclicDependency`, `WorkflowError::CyclicDependency` | The dependency graph has a cycle. `cycle` lists the task IDs. | Remove the cycle from the `dependencies` lists of the `#[task]` attributes. |
| `ValidationError::MissingDependency` | A task has a dependency on an ID that does not exist. | Look for a typing error. |
| `ValidationError::DuplicateTaskId`, `RegistrationError::DuplicateTaskId` | The registry gets a task two times under the same namespace (tenant, package, workflow and task ID). | Give each task an ID that is unique in its workflow. Two workflows may each have a task with the same `id`; inside one `#[workflow]` module a duplicate `id` is a compile error. |
| `DatabaseError::UnknownBackend` | The database URL has a scheme of no backend of this build. The error names the scheme, not the URL. | Use `postgres://`, `postgresql://` or `sqlite://` (when the build has the backend). |
| `ValidationError::WorkflowNotFound`, `WorkflowExecutionError::WorkflowNotFound` | The registry does not have the workflow. | Give the correct name to `runner.execute()`. Make sure that the build compiles and links the `#[workflow]` module. |
| `WorkflowError::UnreachableTask` | The dependencies of a task make an island with no connection to the rest of the graph. | Connect the task to a root task. |
| `ExecutorError::TaskNotFound` | The code defines the task, but the registry does not have it. | In embedded mode, make sure that the binary links the workflow module. In packaged mode, make sure that the runner loaded the package. |
| `ExecutorError::ContextTooLarge` | A task context is larger than the hard size limit. The task fails with no retry, whatever its retry policy is. | Write large data to storage in the task, and put a reference in the context. |
| `ExecutorError::Semaphore` | The runner shuts down. | None: in normal operation this is not an error. |
| `WorkflowExecutionError::Timeout` | The execution ran longer than `workflow_timeout`. | Increase `workflow_timeout` in `DefaultRunnerConfig`. |
| `WorkflowExecutionError::Configuration` | The runner configuration is not valid, for example a bad schema name or no database URL. | Examine the database URL and the schema name. |
| `CronError::InvalidExpression` | The cron expression has a bad format. | Give 5 fields (minute, hour, day of month, month, day of week), or 6 with a seconds field first. The parser refuses a year field. |
| `CronError::InvalidTimezone` | The timezone is not an IANA name. | Use names such as `"America/New_York"` or `"UTC"`. Windows timezone names are not valid. |
| `TriggerError::TriggerNotFound` | The trigger name in `package.toml` matches no registered `#[trigger]` function. | Correct the name. |
| `TriggerError::CursorTooLarge` | The poll returned a cursor of more than 64 KiB of JSON text. The poll fails and the old cursor stays. | Keep less data in the cursor, for example an ID in place of a list. |

## Context errors in task code

The `cloacina_workflow::ContextError` has the variants `Serialization`,
`KeyNotFound`, `TypeMismatch`, `KeyExists`, `Database(String)`,
`ConnectionPool(String)` and `InvalidScope(String)`. It converts to and from
`cloacina::ContextError`, each variant to the variant of the same name.

A `cloacina::ContextError` has no `From` conversion to `TaskError`:
`ContextError::into_task_error(task_id)` makes a `TaskError::ContextError` with
the task ID that the caller gives. Task code that turns a
`cloacina_workflow::ContextError` into a `TaskError` with `?` gets the task ID
`"unknown"` (`UNKNOWN_TASK_ID`). `TaskError::with_task_id(task_id)` replaces
that ID. These call it where they receive the error of a task: the code of
`#[task]`, the in-process executor, the agent and the `cloacina-testing`
runner. Thus the error names its task. A packaged task gets this from the `#[task]` code of
the `cloacina-workflow` version that its build uses.

## See Also

- [Macro Reference](../macros/): the `retry_condition` and `trigger_rules` attributes, which change the error behaviour.
- [Configuration Reference](../configuration/): the timeout and recovery settings.
