---
title: "Task Execution"
description: "The states of a task, how the dispatcher hands a ready task to one executor, how the executor claims, runs, retries and saves it, and why there is no per-task routing"
sidebar:
  order: 30
  label: "Task Execution"
---

The scheduler decides **when** a task may run. The executor decides **how** it
runs. Between them sits the dispatcher. This page follows one task through that
path.

## The states of a task

```mermaid
stateDiagram-v2
    [*] --> NotStarted
    NotStarted --> Ready: dependencies done, rule true
    NotStarted --> Skipped: dependencies done, rule false
    Ready --> Running: claimed by an executor
    Running --> Completed: success
    Running --> Ready: failure, retry left (after the delay)
    Running --> Failed: failure, no retry left
    NotStarted --> Cancelled: execution cancelled
    Ready --> Cancelled: execution cancelled
    Running --> Cancelled: execution cancelled
    Completed --> [*]
    Skipped --> [*]
    Failed --> [*]
    Cancelled --> [*]
```

When an execution is scheduled, each of its tasks gets a row in `NotStarted`,
with attempt 1, its trigger rules and its task configuration. The scheduler loop
moves a task to `Ready` or `Skipped` (see [Trigger rules](../trigger-rules/)).
`Completed`, `Failed`, `Skipped` and `Cancelled` are terminal; a task that waits for a retry
is `Ready` again with a retry time, so the tasks below it keep waiting.

A running task can also carry a sub-status, `Active` or `Deferred`, when it
waits with [deferral](../task-deferral/).

### Cancelled

A task becomes `Cancelled` when a client cancels its execution before the
task ends (`POST /v1/tenants/{tenant_id}/executions/{exec_id}/cancel`, or
`cloacinactl execution cancel`). In one transaction, the server changes the
execution and each of its tasks in `NotStarted`, `Ready` or `Running` to
`Cancelled`. No later write moves a task out of `Cancelled`:

- The dispatcher starts no task of a cancelled execution, and a claim of one
  fails.
- A result, a failure or a retry of the task changes nothing.
- The completion of the execution does not change a cancelled execution to
  `Completed` or `Failed`.

For a task that runs on an agent, the server ends its wait for the result at
once and tells the agent to stop the task. A task that runs in the process of
the server runs to its end, and its result changes nothing. A task that
depends on a cancelled task never becomes ready, because its execution has
ended.

In the Rust result of an embedded execution (`WorkflowExecutionResult`), a
cancelled task reads as `TaskState::Cancelled { cancel_time }`. As with
`Completed` and `Failed`, it is a terminal state: nothing moves it.

## From ready to running

```mermaid
sequenceDiagram
    participant S as Scheduler
    participant D as Dispatcher
    participant E as Executor
    participant DB as Database

    S->>DB: mark the task Ready
    S->>D: TaskReadyEvent
    D->>E: execute(event)
    E->>DB: claim (Ready to Running)
    E->>DB: load the input context
    E->>E: run the task, with its time limit
    E->>DB: save the context, write the final state
    E-->>D: ExecutionResult
```

1. The scheduler marks the task `Ready` and sends a `TaskReadyEvent`. The event
   carries the task execution id, the workflow execution id, the full task name
   and the attempt number. It carries no context: the executor reads the context
   from the database when it runs, so it always has the latest state.
2. The dispatcher hands the event to the configured executor, after a check
   that the executor has room.
3. The executor claims the task, builds its input context, runs it, and writes
   the result: the output context and `Completed`, a retry, or `Failed`.
4. The executor returns an `ExecutionResult` (`Completed`, `Failed`, `Retry` or
   `Skipped`). The dispatcher logs it. All state is written by the executor.

## The dispatcher

```rust
#[async_trait]
pub trait Dispatcher: Send + Sync {
    async fn dispatch(&self, event: TaskReadyEvent) -> Result<(), DispatchError>;
    fn register_executor(&self, key: &str, executor: Arc<dyn TaskExecutor>);
    fn has_capacity(&self) -> bool;
    fn resolve_executor_key(&self, task_name: &str) -> String;
    fn has_executor(&self, key: &str) -> bool;
}
```

`dispatch` always goes to the executor registered under the **default executor**
key. There is no matching of tasks to executors. The key is a setting of the
deployment: `default` (the in-process `ThreadTaskExecutor`) unless set to another
registered key, such as `fleet` for the
[agent fleet](../../service/execution-agent-fleet/). It is set by
`[server].default_executor` in `config.toml`, `CLOACINA_DEFAULT_EXECUTOR`, or
`--default-executor`; the command line and the environment win over the file.
At start, the key must match a registered executor; an unknown key stops the
start with the list of valid keys, and nothing falls back silently.

The dispatcher also sets the task execution id for the call. It is the one point
every executor passes through, so a packaged task can name itself when it calls
the host to defer, whichever executor runs it.

Errors:

| Error | Meaning |
|---|---|
| `ExecutorNotFound` | No executor under the key. The check at start prevents this. |
| `NoCapacity` | The executor has no room; the task stays `Ready`. |
| `ExecutionFailed` | The task failed. |
| `DatabaseError`, `ContextError`, `ValidationError`, `TaskNotFound` | The executor could not read or write what it needed. |

### Why there is no per-task routing

Where a task runs (which node, which hardware) is the concern of the executor,
not of the scheduler. The scheduler and the dispatcher make no per-task choice.
The agent fleet, for example, places tasks on agent pools by the pool, CPU and
memory a task declares. A custom placement belongs inside an executor.

## The executor

```rust
#[async_trait]
pub trait TaskExecutor: Send + Sync {
    async fn execute(&self, event: TaskReadyEvent) -> Result<ExecutionResult, DispatchError>;
    fn has_capacity(&self) -> bool;
    fn metrics(&self) -> ExecutorMetrics;
    fn name(&self) -> &str;
}
```

`ThreadTaskExecutor`, the in-process executor, works like this:

- **Concurrency.** A semaphore holds `max_concurrent_tasks` permits (4 by
  default). A task holds a permit until it ends, or until it defers.
- **Claim.** With `enable_claiming` (on by default), the executor writes its
  runner id to `claimed_by` with a conditional update that only succeeds when
  `claimed_by` is empty, and beats a heartbeat every 10 seconds while the task
  runs. Two runners cannot both claim a task. When a runner dies, its heartbeat
  stops, and the stale claim sweeper makes the task `Ready` again after 60
  seconds. See [Horizontal scaling](../../service/horizontal-scaling/).
- **Run.** Each task runs in its own Tokio task, with a time limit (the task's
  own `timeout_seconds`, or `task_timeout`, 5 minutes by default). A panic or an
  error in one task does not affect the others.
- **Retry.** On failure the executor applies the task's retry policy
  (`retry_attempts`, the backoff, the retry condition). With a retry left, the
  task goes back to `Ready` with a retry time and the attempt count goes up.
  With none left, it is `Failed`.
- **Save.** The output context is saved before the task is marked `Completed`.

Each task may run more than once (a retry, a sweep after a crash), so a task must
be idempotent.

## A custom executor

An executor for another runtime (a batch scheduler, a serverless platform) implements
`TaskExecutor` and registers under its own key; setting the default executor to
that key sends every task to it. The executor must do what `ThreadTaskExecutor`
does: claim the task, read the context from the database, run the task, write
the final state and the output context, and report capacity truthfully through
`has_capacity()`.

## See also

- [Architecture overview](../architecture-overview/): where the dispatcher sits.
- [Task deferral](../task-deferral/): releasing a slot while a task waits.
- [Execution agent fleet](../../service/execution-agent-fleet/): the fleet
  executor.
