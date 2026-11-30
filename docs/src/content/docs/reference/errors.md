---
title: "Error Reference"
description: "Complete reference for all error enums and variants in the Cloacina framework"
sidebar:
  order: 9
---

This page gives the error types of the Cloacina framework. Each type implements the standard `Error` trait through `thiserror`. Each type has structured variants that you can match.

```rust
use cloacina::error::*;
use cloacina::cron_evaluator::CronError;
use cloacina::trigger::TriggerError;
use cloacina::executor::WorkflowExecutionError;
```

## ContextError

Errors of context operations: insert, read and serialize the key-value data of the execution context.

**Defined in:** `cloacina::error::ContextError`

| Variant | Fields | Description |
|---|---|---|
| `Serialization` | `serde_json::Error` | A context value cannot be serialized or deserialized. |
| `KeyNotFound` | `String` | The context does not have the key. |
| `TypeMismatch` | `String` | The context has the key, but its value cannot be deserialized to the requested type. |
| `KeyExists` | `String` | An insert used a key that exists. Use `update` for an existing key. |
| `Database` | `diesel::result::Error` | A database operation of the context failed. |
| `ConnectionPool` | `String` | The context cannot get a connection from the database pool. |
| `InvalidScope` | `String` | The execution scope is not valid for this context operation. |

The `cloacina_workflow` crate has its own `ContextError`, which tasks use. It has the variants `Serialization`, `KeyNotFound`, `TypeMismatch`, `KeyExists`, `Database(String)`, `ConnectionPool(String)` and `InvalidScope(String)`.

**Common causes:**

- `KeyNotFound`: A task reads a key that no earlier task set. Examine the task order and the dependencies.
- `TypeMismatch`: A task inserted the value as one type, and another task reads it as a different type. Use the same type on both sides.
- `KeyExists`: The task calls `insert` for a key that exists. Use `update`.

## TaskError

Errors of task execution. A `#[task]` function returns this type.

**Defined in:** `cloacina_workflow::TaskError`. The `cloacina` crate re-exports it as `cloacina::error::TaskError`.

| Variant | Fields | Description |
|---|---|---|
| `ExecutionFailed` | `message: String`, `task_id: String`, `timestamp: DateTime<Utc>` | The task failed. `message` holds the error text of the task function. |
| `DependencyNotSatisfied` | `dependency: String`, `task_id: String` | A dependency did not complete successfully. |
| `Timeout` | `task_id: String`, `timeout_seconds: u64` | The task ran longer than its timeout. |
| `ContextError` | `task_id: String`, `error: cloacina_workflow::ContextError` | A context operation in the task failed. |
| `ValidationFailed` | `message: String` | A check before the execution failed. |
| `Unknown` | `task_id: String`, `message: String` | An error of no known class. |
| `ReadinessCheckFailed` | `task_id: String` | The readiness check of the task failed. |
| `TriggerRuleFailed` | `task_id: String` | The trigger rule of the task is false, so the task does not run. |

**Common causes:**

- `ExecutionFailed`: The `#[task]` function returned `Err`. Read `message` for the original error.
- `Timeout`: Increase `task_timeout` in `DefaultRunnerConfig`, or make the task faster.
- `DependencyNotSatisfied`: A dependency task failed or was skipped.
- `TriggerRuleFailed`: The `trigger_rules` attribute of the task is false at run time.

## ValidationError

Errors of workflow graph validation and dependency resolution.

**Defined in:** `cloacina::error::ValidationError`

| Variant | Fields | Description |
|---|---|---|
| `CyclicDependency` | `cycle: Vec<String>` | The dependency graph has a cycle. `cycle` lists the task IDs of the cycle. |
| `MissingDependency` | `task: String`, `dependency: String` | A task has a dependency on a task ID that is not registered. |
| `DuplicateTaskId` | `String` | Two tasks in one workflow have the same ID. |
| `EmptyWorkflow` | -- | The workflow has no tasks. |
| `InvalidGraph` | `message: String` | The graph structure is not valid. |
| `WorkflowNotFound` | `String` | The workflow is not registered. |
| `ExecutionFailed` | `message: String` | A workflow execution failed. |
| `TaskSchedulingFailed` | `task_id: String` | The runner cannot schedule the task. |
| `InvalidTriggerRule` | `String` | A trigger rule has a format that is not valid. |
| `InvalidPredicate` | `String` | The CEL predicate of a reactor subscription does not compile. The runner refuses it before it writes the subscription (CLOACI-T-0602). |
| `InvalidTaskName` | `String` | A task name does not obey the naming rules. |
| `ContextEvaluationFailed` | `key: String` | A trigger rule refers to a context value that cannot be evaluated. |
| `RecoveryFailed` | `message: String` | A recovery operation failed. |
| `TaskRecoveryAbandoned` | `task_id: String`, `attempts: i32` | The runner stopped the recovery of this task after too many attempts. |
| `WorkflowRecoveryFailed` | `workflow_execution_id: Uuid` | The recovery of a workflow execution failed. |
| `DatabaseConnection` | `message: String` | The connection to the database failed. |
| `DatabaseQuery` | `message: String` | A database query failed. |
| `Database` | `diesel::result::Error` | A diesel database error. |
| `ConnectionPool` | `String` | The runner cannot get a connection from the database pool. |
| `InvalidStateTransition` | `id: i64`, `from: String`, `to: String` | A row of the delivery outbox cannot move from its state to the requested state, for example an ack of a pending row (CLOACI-T-0625). |
| `Context` | `ContextError` | A context error occurred during validation. |

**Common causes:**

- `CyclicDependency`: Examine the `dependencies` lists of the `#[task]` attributes, and remove the cycle.
- `MissingDependency`: A task has a dependency on an ID that does not exist. Look for a typing error.
- `DuplicateTaskId`: Two tasks have the same `id`. Each task ID must be unique in its workflow.
- `WorkflowNotFound`: The registry does not have the workflow. Make sure that the build compiles and links the `#[workflow]` module.

## ExecutorError

Errors of task execution and workflow management.

**Defined in:** `cloacina::error::ExecutorError`

| Variant | Fields | Description |
|---|---|---|
| `Database` | `diesel::result::Error` | A database error of the execution records. |
| `ConnectionPool` | `String` | The executor cannot get a connection from the database pool. |
| `TaskNotFound` | `String` | The task ID is not in the global task registry. |
| `TaskExecution` | `TaskError` | A task returned an error. |
| `Context` | `ContextError` | A context operation failed. |
| `TaskTimeout` | -- | A task ran longer than its timeout. This variant has no task ID. |
| `ClaimLost` | -- | The runner lost its claim on the task: the heartbeat expired and another runner claimed the task. |
| `Semaphore` | `tokio::sync::AcquireError` | The executor cannot get the concurrency semaphore. This occurs when the runtime shuts down. |
| `WorkflowExecutionNotFound` | `Uuid` | No workflow execution has this ID. |
| `Serialization` | `serde_json::Error` | The execution state cannot be serialized or deserialized. |
| `InvalidScope` | `String` | The context scope is not valid. |
| `Validation` | `ValidationError` | A validation error occurred during the execution. |
| `ContextLoadFailed` | `String` | The executor cannot load the stored context of an execution. |
| `ContextTooLarge` | `kind: &'static str`, `task: String`, `size_bytes: u64`, `limit_bytes: u64`, `largest_keys: String` | A task context is larger than the hard size limit (CLOACINA-T-1047). `kind` is `result` (the context that the task returned) or `input` (the context built from its dependencies). `largest_keys` lists the largest top-level keys. The task fails, and the executor does not retry it, whatever its retry policy is. |

**Common causes:**

- `TaskNotFound`: The code defines the task, but the registry does not have it. In embedded mode, make sure that the binary links the workflow module. In packaged mode, make sure that the runner loaded the package.
- `TaskTimeout`: The task ran longer than `task_timeout`. Increase the timeout, or make the task faster.
- `Semaphore`: The runner shuts down. In normal operation this is not an error.
- `ContextTooLarge`: Write large data to storage in the task, and put a reference in the context.

## RegistrationError

Errors of task registration in the global registry.

**Defined in:** `cloacina::error::RegistrationError`

| Variant | Fields | Description |
|---|---|---|
| `DuplicateTaskId` | `id: String` | A task with this ID is registered. |
| `InvalidTaskId` | `message: String` | The task ID has characters that are not valid, or another format error. |
| `RegistrationFailed` | `message: String` | The registration failed. |

**Common causes:**

- `DuplicateTaskId`: The registry gets a task two times under the same namespace (tenant, package, workflow and task ID). Two workflows may each have a task with the same `id`; inside one `#[workflow]` module a duplicate `id` is a compile error.

## WorkflowError

Errors of workflow construction and management.

**Defined in:** `cloacina::error::WorkflowError`

| Variant | Fields | Description |
|---|---|---|
| `DuplicateTask` | `String` | The workflow has a task with this ID. |
| `TaskNotFound` | `String` | The workflow does not have the task ID. |
| `InvalidDependency` | `String` | A dependency reference is not valid. |
| `CyclicDependency` | `Vec<String>` | The dependency graph has a cycle. |
| `UnreachableTask` | `String` | No path goes from a root task to this task, so it never runs. |
| `RegistryError` | `String` | An operation on the workflow registry failed. |
| `TaskError` | `String` | A task error occurred during a workflow operation. |
| `ValidationError` | `String` | A validation failed. |

**Common causes:**

- `UnreachableTask`: The dependencies of a task make an island that has no connection to the rest of the graph.
- `CyclicDependency`: The same cause as `ValidationError::CyclicDependency`.

## SubgraphError

Errors of the creation of a workflow subgraph, for partial execution or analysis.

**Defined in:** `cloacina::error::SubgraphError`

| Variant | Fields | Description |
|---|---|---|
| `TaskNotFound` | `String` | The workflow graph does not have the task. |
| `UnsupportedOperation` | `String` | The subgraph operation is not supported. |

## WorkflowExecutionError

The top-level errors of a workflow execution.

**Defined in:** `cloacina::executor::WorkflowExecutionError`

| Variant | Fields | Description |
|---|---|---|
| `DatabaseConnection` | `message: String` | The connection to the database failed. |
| `WorkflowNotFound` | `workflow_name: String` | The workflow is not registered. |
| `ExecutionFailed` | `message: String` | The workflow execution failed. |
| `Timeout` | `timeout_seconds: u64` | The workflow execution ran longer than `workflow_timeout`. |
| `Validation` | `ValidationError` | A validation error occurred. |
| `TaskExecution` | `TaskError` | A task error came up to the workflow level. |
| `Executor` | `ExecutorError` | An executor error occurred. |
| `Configuration` | `message: String` | The runner configuration is not valid, for example a schema name with characters that are not valid, or no database URL. |

**Common causes:**

- `WorkflowNotFound`: Give the correct workflow name to `runner.execute()`. Examine the registration.
- `Timeout`: Increase `workflow_timeout` in `DefaultRunnerConfig`.
- `Configuration`: Examine the format of the database URL and the schema name.

## CronError

Errors of the parse and evaluation of a cron expression.

**Defined in:** `cloacina_workflow::cron_evaluator::CronError`. The `cloacina` crate re-exports it as `cloacina::cron_evaluator::CronError`.

| Variant | Fields | Description |
|---|---|---|
| `InvalidExpression` | `String` | The cron expression has a format that is not valid. |
| `InvalidTimezone` | `String` | The timezone string is not a valid IANA timezone. |
| `NoNextExecution` | -- | The evaluator cannot find a next execution time. |
| `CronParsingError` | `String` | A parse error of the `croner` crate. |

**Common causes:**

- `InvalidExpression`: Give 5 fields (minute, hour, day of month, month, day of week), or 6 fields with a seconds field first. The parser refuses a year field.
- `InvalidTimezone`: Use IANA timezone names (for example `"America/New_York"`, `"Europe/London"`, `"UTC"`). Windows timezone names are not valid.
- `NoNextExecution`: The time range of the search has no execution time.

## TriggerError

Errors of trigger operations.

**Defined in:** `cloacina::trigger::TriggerError`

| Variant | Fields | Description |
|---|---|---|
| `PollError` | `message: String` | The poll function of the trigger returned an error. |
| `ContextError` | `ContextError` | The context for the triggered workflow cannot be made or changed. |
| `TriggerNotFound` | `name: String` | The trigger is not registered. |
| `Database` | `diesel::result::Error` | A database error of the trigger schedule. |
| `ConnectionPool` | `String` | The scheduler cannot get a connection from the database pool. |
| `WorkflowSchedulingFailed` | `workflow: String`, `message: String` | The scheduler cannot schedule the workflow of the trigger. |

The `cloacina_workflow` crate has a different `TriggerError` with fewer variants. A `#[trigger]` function returns this type:

| Variant | Fields | Description |
|---|---|---|
| `PollError` | `message: String` | The poll failed. |
| `ContextError` | `cloacina_workflow::ContextError` | The context cannot be made. |

**Common causes:**

- `PollError`: The poll function of the trigger failed. Read the message.
- `TriggerNotFound`: The trigger name in `package.toml` does not match a registered `#[trigger]` function.

## CheckpointError

Errors of the checkpoint of task state for recovery.

**Defined in:** `cloacina_workflow::CheckpointError`. The `cloacina` crate re-exports it as `cloacina::error::CheckpointError`.

| Variant | Fields | Description |
|---|---|---|
| `SaveFailed` | `task_id: String`, `message: String` | The checkpoint cannot be saved. |
| `LoadFailed` | `task_id: String`, `message: String` | The checkpoint cannot be loaded. |
| `Serialization` | `serde_json::Error` | The checkpoint data cannot be serialized or deserialized. |
| `StorageError` | `message: String` | The checkpoint storage returned an error. |
| `ValidationFailed` | `message: String` | The checkpoint data is not valid. |

## Error Conversion

These `From` implementations convert one error to another:

| From | To |
|---|---|
| `serde_json::Error` | `ContextError::Serialization` |
| `serde_json::Error` | `ExecutorError::Serialization` |
| `serde_json::Error` | `CheckpointError::Serialization` |
| `diesel::result::Error` | `ContextError::Database` |
| `diesel::result::Error` | `ValidationError::Database` |
| `diesel::result::Error` | `ExecutorError::Database` |
| `diesel::result::Error` | `TriggerError::Database` |
| `cloacina_workflow::ContextError` | `ContextError` (each variant to the variant of the same name) |
| `ContextError` | `cloacina_workflow::ContextError` (each variant to the variant of the same name) |
| `ContextError` | `ValidationError::Context` |
| `ContextError` | `ExecutorError::Context` |
| `ContextError` | `TriggerError::ContextError` |
| `cloacina_workflow::ContextError` | `TaskError::ContextError` with the task ID `"unknown"` (`UNKNOWN_TASK_ID`) |
| `TaskError` | `ExecutorError::TaskExecution` |
| `TaskError` | `WorkflowExecutionError::TaskExecution` |
| `ValidationError` | `ExecutorError::Validation` |
| `ValidationError` | `WorkflowExecutionError::Validation` |
| `ExecutorError` | `WorkflowExecutionError::Executor` |
| `tokio::sync::AcquireError` | `ExecutorError::Semaphore` |
| `cloacina_workflow::TriggerError` | `TriggerError::PollError` |
| `PoolError` (deadpool) | `ContextError::ConnectionPool` |
| `PoolError` (deadpool) | `ValidationError::ConnectionPool` |
| `PoolError` (deadpool) | `ExecutorError::ConnectionPool` |
| `PoolError` (deadpool) | `TriggerError::ConnectionPool` |

A `ContextError` has no `From` conversion to `TaskError`. `ContextError::into_task_error(task_id)` makes a `TaskError::ContextError` with the task ID that the caller gives.

Task code that turns a `cloacina_workflow::ContextError` into a `TaskError` with `?` gets the task ID `"unknown"`, because the conversion does not know the task. `TaskError::with_task_id(task_id)` replaces that ID and keeps any other. These call it where they receive the error of a task: the code of `#[task]`, the in-process executor, the agent and the `cloacina-testing` runner. Thus the error names its task. A packaged task gets this from the `#[task]` code of the `cloacina-workflow` version that its build uses.

## See Also

- [Macro Reference](../macros/): the `retry_condition` and `trigger_rules` attributes, which change the error behaviour.
- [Configuration Reference](../configuration/): the timeout and recovery settings.
- [Cron Scheduling Architecture](../../explanation/engine/cron-scheduling/): the recovery behaviour for cron errors.
