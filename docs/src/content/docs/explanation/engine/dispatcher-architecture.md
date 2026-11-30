---
title: "Task Execution"
description: "The states of a task, how the dispatcher hands a ready task to one executor, how the executor claims, runs, retries and saves it, and why there is no per-task routing"
sidebar:
  order: 30
  label: "Task Execution"
---

The scheduler decides **when** a task may run, the executor decides **how**,
and the dispatcher sits between them.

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

Each task of a new execution gets a row in `NotStarted`, with attempt 1. The
scheduler loop moves it to `Ready` or `Skipped` (see
[Trigger rules](../trigger-rules/)). A task that waits for a retry is `Ready`
again with a retry time, so the tasks below it keep waiting.

A running task can also carry a sub-status, `Active` or `Deferred`, when it
waits with [deferral](../task-deferral/).

### Cancelled

A task becomes `Cancelled` when a client cancels its execution before the task
ends. In one transaction, the server moves the execution and each of its tasks
in `NotStarted`, `Ready` or `Running` to `Cancelled`. No later write moves a
task out of `Cancelled`: the dispatcher starts no task of a cancelled
execution, a claim fails, a result or a retry changes nothing, and the
execution does not become `Completed` or `Failed`. A task on an agent is told
to stop; a task in the server process runs to its end, and its result changes
nothing. A task that depends on a cancelled task never becomes ready. In an embedded
result, a cancelled task reads as `TaskState::Cancelled { cancel_time }`. To cancel,
see the [HTTP API](../../../reference/http-api/) and the
[CLI](../../../reference/cli/).

## From ready to running

1. The scheduler marks the task `Ready` and sends a `TaskReadyEvent` with the
   ids, the task name and the attempt number, but no context: the executor reads
   the context from the database when it runs, so it has the latest state.
2. The dispatcher hands the event to the executor, if it has room.
3. The executor claims the task, builds its input context, runs it, and writes
   the result: the output context and `Completed`, a retry, or `Failed`.
4. The executor returns an `ExecutionResult`, which the dispatcher logs. All
   state is written by the executor.

## The dispatcher

`dispatch` always goes to the executor registered under the **default executor**
key. There is no matching of tasks to executors. The key is a setting of the
deployment (`--default-executor`; see
[configuration](../../../reference/configuration/)): `default` (the in-process
`ThreadTaskExecutor`) or another registered key, such as `fleet` for the
[agent fleet](../../service/execution-agent-fleet/). An unknown key stops the
start with the list of valid keys; nothing falls back silently.

The dispatcher also sets the task execution id for the call. It is the one point
every executor passes through, so a packaged task can name itself when it calls
the host to defer, whichever executor runs it.

A dispatch error says that no executor is under the key (the start check
prevents it), that the executor has no room (the task stays `Ready`), that the
task failed, or that the executor could not read or write what it needed.

### Why there is no per-task routing

Where a task runs (which node, which hardware) is the concern of the executor,
not of the scheduler or the dispatcher. The agent fleet, for example, places
tasks on pools by the pool, CPU and memory a task declares. A custom placement
belongs inside an executor.

## The executor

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
  With a retry left, the task goes back to `Ready` with a retry time and the
  attempt count goes up; with none left, it is `Failed`.
- **Save.** The output context is saved before the task is marked `Completed`.

Each task may run more than once (a retry, a sweep after a crash), so a task must
be idempotent.

## A custom executor

An executor for another runtime (a batch scheduler, a serverless platform)
implements `TaskExecutor` and registers under its own key; making that key the
default sends every task to it. It must do what `ThreadTaskExecutor` does: claim the task, read the context from the database, run the task, write
the final state and the output context, and report capacity truthfully through
`has_capacity()`.

## See also

- [Task deferral](../task-deferral/) · [Execution agent fleet](../../service/execution-agent-fleet/)
- The `Dispatcher` and `TaskExecutor` traits: the Rust API docs of `cloacina::dispatcher`.
