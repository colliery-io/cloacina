---
title: "Architecture Overview"
description: "How the runner, the schedulers, the dispatcher and the database fit together, in each way to run Cloacina, and how the crates are split"
sidebar:
  order: 1
---

Cloacina is one engine that runs in three hosts: an application that embeds the
library, the local daemon, and the multi-tenant server. This page explains the
parts of the engine, how an execution moves through them, and why the crates are
split as they are.

## Three hosts, one engine

**Embedded library.** You link the `cloacina` crate (or the `cloaca` Python
module) into your application and drive it through the runner
(`DefaultRunner`). There is no separate process. Your application owns the
runner and calls `shutdown()` when it is done. The database URL picks the
backend: SQLite for one process, PostgreSQL for shared state and tenants.

```rust
let runner = DefaultRunner::new("sqlite://./app.db").await?;
let result = runner.execute("etl", Context::new()).await?;
```

**Daemon (`cloacinactl daemon`).** A local process that watches directories for
`.cloacina` packages, loads them, and runs their cron schedules and triggers. It
builds a runner on SQLite, a filesystem package registry, and a reconciler that
keeps the loaded packages equal to what is on disk. SIGHUP reloads the
configuration and the watch directories; SIGINT and SIGTERM drain running work.
The daemon hosts no graph scheduler: when a package declares reactors, the
reconciler logs a warning and skips them.

**Server (`cloacina-server`).** A multi-tenant HTTP and WebSocket API. Each
tenant is a PostgreSQL schema with its own runner. The server adds
authentication, package upload, the compiler (`cloacina-compiler`) and agent
(`cloacina-agent`) fleet, and the graph scheduler for computation graphs. See
[Multi-tenancy](../../service/multi-tenancy/) and
[Execution agent fleet](../../service/execution-agent-fleet/).

## The parts of a runner

```mermaid
graph TB
    DR[DefaultRunner]
    TS[TaskScheduler]
    US[Scheduler: cron and triggers]
    DD[DefaultDispatcher]
    EX[Executor: ThreadTaskExecutor or fleet]
    RR[RegistryReconciler]
    SCS[StaleClaimSweeper]
    DB[(Database)]

    DR --> TS
    DR --> US
    DR --> RR
    TS -->|TaskReadyEvent| DD
    DD --> EX
    US -->|start an execution| DR
    TS --> DB
    EX --> DB
    US --> DB
    RR --> DB
    SCS --> DB
```

- **DefaultRunner** owns the database pool, the configuration and the
  background services. It also implements `WorkflowExecutor`, the interface the
  cron and trigger scheduler uses to start an execution.
- **TaskScheduler** turns a workflow into rows: it stores the input context,
  then creates the workflow execution and one task execution per task in one
  transaction. Its loop then finds tasks whose dependencies are done, evaluates
  their [trigger rules](../trigger-rules/), marks them `Ready` or `Skipped`, and
  sends a `TaskReadyEvent` for each ready task.
- **DefaultDispatcher** hands each event to the one configured executor. See
  [Task execution](../dispatcher-architecture/).
- **ThreadTaskExecutor** runs tasks in this process, with a semaphore for
  concurrency, a time limit per task, retries and context persistence.
- **Scheduler** (cron and triggers) fires workflows from cron schedules and
  trigger polls. See [Cron scheduling](../cron-scheduling/).
- **RegistryReconciler** loads and unloads packages so the runtime matches the
  package registry.
- **StaleClaimSweeper** finds claimed tasks whose heartbeat stopped (the runner
  died) and makes them `Ready` again. See
  [Horizontal scaling](../../service/horizontal-scaling/).

## How an execution moves

```mermaid
sequenceDiagram
    participant C as Caller
    participant R as DefaultRunner
    participant S as TaskScheduler
    participant D as Dispatcher
    participant E as Executor
    participant DB as Database

    C->>R: execute("etl", context)
    R->>S: schedule the execution
    S->>DB: store the context
    S->>DB: execution and task rows (one transaction)
    loop scheduler loop
        S->>DB: find tasks whose dependencies are done
        S->>DB: mark Ready or Skipped
        S->>D: TaskReadyEvent
    end
    D->>E: execute(event)
    E->>DB: claim, load the input context
    E->>E: run the task
    E->>DB: save the output context, mark Completed
    S->>DB: mark the execution Completed
    R-->>C: result
```

Three choices shape this path:

1. **The execution and its tasks are written in one transaction**, so the
   scheduler loop never sees an execution without its tasks.
2. **The scheduler pushes events to the executor** through the dispatcher. An
   executor does not poll the database for work, and the executor can be
   replaced (in process, or the agent fleet) without a change to the scheduler.
3. **The output context of each task is saved before the task is marked
   `Completed`.** A crash between tasks loses no data: the next task reads the
   saved contexts.

A task is claimed with a conditional update: the claim writes the runner id to
`claimed_by` only where `claimed_by` is empty. The runner then beats a heartbeat
on the row while the task runs. Two runners on one database cannot both claim a
task, and the sweeper frees the claim of a runner that died.

## Background services

`DefaultRunner` starts these as Tokio tasks. Each one stops on the shared
shutdown signal, and `shutdown()` waits for them before it closes the pool.

| Service | Runs when | Default |
|---|---|---|
| Task scheduler loop | always | on |
| Cron and trigger scheduler | `enable_cron_scheduling` or `enable_trigger_scheduling` | on |
| Cron recovery | cron scheduling and `cron_enable_recovery` | on |
| Registry reconciler | `enable_registry_reconciler` | on |
| Stale claim sweeper | `enable_claiming` | on |

The options are on `DefaultRunnerConfig`; see the
[configuration reference](../../../reference/configuration/).

## Crate structure

The workspace has fifteen crates.

| Crate | Holds |
|---|---|
| `cloacina` | The engine: runner, schedulers, executor, dispatcher, DAL, registry, reconciler, packaging, security, the computation-graph runtime |
| `cloacina-workflow` | The author types: `Task`, `Trigger`, `Context`, `TaskNamespace`, retry policies, the cron evaluator |
| `cloacina-macros` | The procedural macros: `#[task]`, `#[workflow]`, `#[trigger]`, `#[reactor]`, `#[computation_graph]`, the accumulator macros, the constructor macros |
| `cloacina-computation-graph` | The graph types: `InputCache`, `GraphResult`, the graph and reactor traits, the bincode helpers |
| `cloacina-workflow-plugin` | The FFI interface of a package (`CloacinaPlugin`), the `package!()` shell, the manifest types, the inventory entry types |
| `cloacina-python` | The PyO3 bindings behind the `cloaca` module |
| `cloacina-api-types` | Wire types shared by the HTTP and WebSocket APIs |
| `cloacina-client` | The Rust client for the HTTP API |
| `cloacina-constructor-contract` | The constructor and provider contract types; builds for host targets and `wasm32-wasip2` |
| `cloacina-testing` | `TestRunner`, assertions and boundary emitters for tests without a database |
| `cloacina-build` | A `build.rs` helper for binaries that link PyO3 (the libpython rpath) |
| `cloacinactl` | The operator CLI |
| `cloacina-server` | The server |
| `cloacina-agent` | The agent |
| `cloacina-compiler` | The compiler, which builds uploaded package source into artifacts |

```mermaid
graph LR
    CM[cloacina-macros] -.generated code uses.-> CW[cloacina-workflow]
    CM -.-> CWP[cloacina-workflow-plugin]
    CW --> C[cloacina]
    CCG[cloacina-computation-graph] --> C
    CWP --> C
    C --> CPY[cloacina-python]
    C --> CS[cloacina-server]
    C --> CAG[cloacina-agent]
    C --> CC[cloacina-compiler]
    C --> CTL[cloacinactl]
    CAT[cloacina-api-types] --> CCL[cloacina-client]
    CCL --> CTL
    CAT --> CS
    CW --> CT[cloacina-testing]
```

Two splits matter:

- **`cloacina-workflow` breaks a cycle.** Code that the macros generate needs
  the `Task` trait and `Context`, and `cloacina` depends on the macros. With the
  author types in their own crate, generated code refers to
  `cloacina_workflow::*` and not to the engine. The same split keeps a package
  free of the engine: a package cdylib depends on `cloacina-workflow` and
  `cloacina-workflow-plugin`, not on `cloacina`, so it carries no database
  driver, executor or scheduler.
- **`cloacina-python` keeps libpython out of Rust binaries.** The bindings are
  not in `cloacina`, so a Rust-only build never links PyO3.

## See also

- [Task execution](../dispatcher-architecture/): the dispatcher, the executor
  and the task states.
- [Context](../context-management/): how data moves between tasks.
- [Packages and the FFI boundary](../packaging/): how packaged code is loaded.
- [Computation graph architecture](../architecture/): the other execution model.
