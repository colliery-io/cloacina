---
title: "Task Execution"
description: "The states of a task, how the dispatcher hands a ready task to one executor, how the executor claims, runs, retries and saves it, and why there is no per-task routing"
sidebar:
  order: 30
  label: "Task Execution"
---

The scheduler decides **when** a task may run, the executor decides **how**,
and the dispatcher sits between them.

## The containers

The diagram shows the containers of the server that take part when a
workflow runs. For all the containers and the systems around them, see
[The system](../architecture-overview/#the-system).

```mermaid
C4Container
    title Containers of workflow execution

    System_Boundary(cloacina, "Cloacina") {
        Container(cloacinactl, "cloacinactl", "Rust CLI", "Starts, watches and cancels an execution through the HTTP API.")
        Container(ui, "Web UI", "Leptos, WebAssembly", "Starts and watches an execution, in the browser.")
        Container(agent, "cloacina-agent", "Rust", "Runs the tasks of one tenant in worker processes.")
        ContainerDb(db, "Database", "PostgreSQL", "Holds the executions, the tasks and the contexts of each tenant.")
        Container(server, "cloacina-server", "Rust, axum", "Schedules the tasks of each execution and gives each ready task to an executor.")
    }

    Rel(cloacinactl, server, "Starts an execution", "HTTP")
    Rel(ui, server, "Starts an execution", "HTTP")
    Rel(agent, server, "Gets a work packet, reports the result", "HTTP, WebSocket")
    Rel(server, db, "Reads and writes the state", "SQL")

    UpdateRelStyle(cloacinactl, server, $offsetX="-110")
    UpdateRelStyle(agent, server, $offsetX="45")
    UpdateRelStyle(server, db, $offsetX="-60", $offsetY="85")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The server writes all the state of an execution. An agent has no database
connection: it gets a task from the server and reports the result to the
server. A server with `--single-trust` can run each task in its own process;
then no agent takes part. The daemon and an application that embeds the library
are one process and a database, with the same components as the server but
without `FleetExecutor`.

## The components

Two diagrams show the components of `cloacina-server` that run a workflow.
Each tenant has its own `DefaultRunner` with these components. The first
diagram goes from the start of an execution to the dispatch of a ready task.

```mermaid
C4Component
    title Components of scheduling in cloacina-server

    Container_Boundary(server, "cloacina-server") {
        Component(routes_executions, "routes::executions", "Rust, axum", "Starts an execution for a request of the HTTP API.")
        Component(default_runner, "DefaultRunner", "Rust", "Owns the background services, and starts an execution as a WorkflowExecutor.")
        Component(scheduler, "Scheduler", "Rust", "Starts a workflow when a cron schedule is due or a trigger fires.")
        Component(task_scheduler, "TaskScheduler", "Rust", "Creates the rows of an execution, and runs the scheduler loop.")
        Component(scheduler_loop, "SchedulerLoop", "Rust", "Marks each task Ready or Skipped, and dispatches the ready tasks.")
        Component(default_dispatcher, "DefaultDispatcher", "Rust", "Gives each ready task to the default executor.")
    }

    Container_Boundary(db, "Database") {
        ComponentDb(workflow_executions, "workflow_executions", "Table", "Holds one row for each execution.")
        ComponentDb(task_executions, "task_executions", "Table", "Holds one row for each task, with its state and its claim.")
    }

    Rel(routes_executions, default_runner, "Calls execute_async_with_priority")
    Rel(scheduler, default_runner, "Calls execute_async")
    Rel(default_runner, task_scheduler, "Calls schedule_workflow_execution")
    Rel(task_scheduler, scheduler_loop, "Calls run")
    Rel(scheduler_loop, default_dispatcher, "Calls dispatch with a TaskReadyEvent")
    Rel(task_scheduler, workflow_executions, "Creates the execution", "SQL")
    Rel(task_scheduler, task_executions, "Creates the tasks", "SQL")
    Rel(scheduler_loop, task_executions, "Marks tasks Ready or Skipped", "SQL")

    UpdateRelStyle(routes_executions, default_runner, $offsetY="-75")
    UpdateRelStyle(scheduler, default_runner, $offsetY="-75")
    UpdateRelStyle(default_runner, task_scheduler, $offsetX="30")
    UpdateRelStyle(task_scheduler, scheduler_loop, $offsetY="85")
    UpdateRelStyle(scheduler_loop, default_dispatcher, $offsetY="85")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

`TaskScheduler` also stores the input context of the execution, in the
`contexts` table. `SchedulerLoop` makes a pass each 100 ms by default. When
all the tasks of an execution are done, it also writes the final state of the
execution to `workflow_executions`. On PostgreSQL, a pass dispatches a
maximum of 64 ready tasks at the same time, in the order of their priority;
on SQLite it dispatches them one at a time. `Scheduler` runs only when cron
scheduling or trigger scheduling is on.

The second diagram shows what an executor does with a ready task.

```mermaid
C4Component
    title Components of the executors in cloacina-server

    Container_Boundary(server, "cloacina-server") {
        Component(thread_task_executor, "ThreadTaskExecutor", "Rust", "Claims a task and runs it in this process.")
        Component(default_dispatcher, "DefaultDispatcher", "Rust", "Gives each ready task to the default executor.")
        Component(fleet_executor, "FleetExecutor", "Rust", "Claims a task, sends it to an agent and waits for the report.")
        Component(task_context_builder, "TaskContextBuilder", "Rust", "Builds the input context of a task from the contexts of its dependencies.")
        Component(task_result_handler, "TaskResultHandler", "Rust", "Saves the output context and the new state of a task, or schedules a retry.")
        Component(stale_claim_sweeper, "StaleClaimSweeper", "Rust", "Finds each claim whose heartbeat stopped, and makes the task Ready again.")
    }

    Container_Boundary(db, "Database") {
        ComponentDb(contexts, "contexts", "Table", "Holds the input context of each execution and the output context of each task.")
        ComponentDb(task_executions, "task_executions", "Table", "Holds one row for each task, with its state and its claim.")
    }

    Rel(default_dispatcher, thread_task_executor, "Calls execute")
    Rel(default_dispatcher, fleet_executor, "Calls execute")
    Rel(thread_task_executor, task_context_builder, "Calls build")
    Rel(thread_task_executor, task_result_handler, "Calls handle_outcome")
    Rel(fleet_executor, task_context_builder, "Calls build")
    Rel(fleet_executor, task_result_handler, "Calls handle_outcome")
    Rel(task_context_builder, contexts, "Reads the contexts", "SQL")
    Rel(task_result_handler, contexts, "Saves the output context", "SQL")
    Rel(task_result_handler, task_executions, "Writes the new state", "SQL")
    Rel(stale_claim_sweeper, task_executions, "Releases stale claims", "SQL")

    UpdateRelStyle(default_dispatcher, thread_task_executor, $offsetY="-70")
    UpdateRelStyle(default_dispatcher, fleet_executor, $offsetY="-70")
    UpdateRelStyle(fleet_executor, task_result_handler, $offsetX="40")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The dispatcher calls one executor only: the executor under the default
executor key. The two executors use the same `TaskContextBuilder` and the same
`TaskResultHandler`, so a task gets the same input context and the same state
changes on each of them. Each executor also writes its claim and its
heartbeat to `task_executions`; the diagram does not show these relations.
For the components that take a task from `FleetExecutor` to an agent, see
[The agent fleet](../../service/execution-agent-fleet/).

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
to stop. A task in the server process stops at its next `await` after a
heartbeat; code that does not wait runs to its end, and its result changes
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
start with the list of valid keys; nothing falls back silently. A server
uses `fleet` unless it runs with `--single-trust`: without that setting, a
different key stops the start.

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
- **Retry.** On failure the executor applies the task's retry policy.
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
