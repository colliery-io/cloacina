---
title: "Architecture Overview"
description: "The system as C4 context and container diagrams, how the runner, the schedulers, the dispatcher and the database fit together in each way to run Cloacina, and how the crates are split"
sidebar:
  order: 1
---

Cloacina is one engine that runs in three hosts: an application that embeds the
library, the local daemon, and the multi-tenant server.

## Three hosts, one engine

**Embedded library.** You link the `cloacina` crate (or the `cloaca` Python
module) into your application and drive it through the
[runner](../../primitives/workflows/runner/). There is no separate process.

**Daemon (`cloacinactl daemon`).** A local process that watches directories for
`.cloacina` packages, loads the Python packages, and runs their cron schedules
and triggers. It does not build Rust packages, so it refuses them. It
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

## The system

The diagrams below show the server host, in the
[C4 model](https://c4model.com/): first Cloacina among its users and the
systems around it, then the containers inside it. The embedded library and
the daemon are one process and a database; see
[Embedded use](../../embed/).

### System context

```mermaid
C4Context
    title System context of Cloacina

    Person(author, "Workflow author", "Writes workflows and computation graphs, and uploads them as packages.")
    Person(tenant_team, "Tenant team", "Runs and watches the executions of one tenant.")
    Person(operator, "Operator", "Deploys the server and manages tenants, keys and limits.")

    System_Ext(idp, "OIDC identity provider", "Signs users in for single sign-on.")
    System(cloacina, "Cloacina", "Runs workflows and computation graphs for many tenants.")
    System_Ext(registry, "Crate and wheel indexes", "crates.io and a Python package index, or mirrors of them.")

    System_Ext(kafka, "Kafka", "Holds the topics that stream accumulators read.")
    SystemDb_Ext(postgres, "PostgreSQL", "Holds all state, in one schema for each tenant.")
    System_Ext(kubernetes, "Kubernetes", "Runs the agents and the compiler of each tenant.")

    Rel(author, cloacina, "Uploads packages")
    Rel(tenant_team, cloacina, "Starts and watches executions")
    Rel(operator, cloacina, "Deploys and manages")
    Rel(cloacina, idp, "Checks sign-ins")
    Rel(cloacina, registry, "Gets build dependencies")
    Rel(cloacina, kafka, "Reads topics")
    Rel(cloacina, postgres, "Reads and writes state")
    Rel(cloacina, kubernetes, "Starts and stops agents and compilers")

    UpdateRelStyle(author, cloacina, $offsetX="-70", $offsetY="-25")
    UpdateRelStyle(operator, cloacina, $offsetX="10", $offsetY="-25")
    UpdateRelStyle(cloacina, idp, $offsetY="-60")
    UpdateRelStyle(cloacina, registry, $offsetY="-60")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

Only PostgreSQL is always needed. Kafka is there when a package uses
`cloacina-provider-kafka`. Kubernetes is there with the `kubernetes`
actuator; the `docker` actuator starts the same containers on a local Docker
daemon, for one user. The compiler reaches the crate and wheel indexes for an
online cargo build and for Python wheels. Two more systems can read from Cloacina: Prometheus scrapes
`/metrics`, and an OpenTelemetry collector gets traces when
`OTEL_EXPORTER_OTLP_ENDPOINT` is set.

### Containers

The first diagram shows the people and the containers. The second shows
which container reaches which outside system.

```mermaid
C4Container
    title Containers of Cloacina

    Person(author, "Workflow author", "Writes workflows and computation graphs, and uploads them as packages.")
    Person(operator, "Operator", "Deploys the server and manages tenants, keys and limits.")
    Person(tenant_team, "Tenant team", "Runs and watches the executions of one tenant.")

    System_Boundary(cloacina, "Cloacina") {
        Container(cloacinactl, "cloacinactl", "Rust CLI", "Packs, signs and uploads packages, and calls the HTTP API.")
        Container(ui, "Web UI", "Leptos, WebAssembly", "Shows and controls one tenant, in the browser. The server serves it.")
        Container(compiler, "cloacina-compiler", "Rust, cargo, uv", "Builds the packages of one tenant.")
        Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
        Container(server, "cloacina-server", "Rust, axum", "The HTTP and WebSocket API, a runner for each tenant, and the fleet control loops.")
        ContainerDb(db, "Database", "PostgreSQL", "A schema for each tenant, and cloacina_global for keys, agents and the delivery outbox.")
    }

    Rel(author, cloacinactl, "Packs and uploads a package")
    Rel(operator, cloacinactl, "Manages tenants and keys")
    Rel(tenant_team, ui, "Starts and watches executions")
    Rel(cloacinactl, server, "Calls the API", "HTTP")
    Rel(ui, server, "Calls the API", "HTTP, WebSocket")
    Rel(compiler, db, "Claims a build, stores the result", "SQL")
    Rel(agent, server, "Gets work, fetches packages, reports results", "HTTP, WebSocket")
    Rel(server, db, "Reads and writes all state", "SQL")

    UpdateRelStyle(author, cloacinactl, $offsetY="-40")
    UpdateRelStyle(operator, cloacinactl, $offsetY="-40")
    UpdateRelStyle(tenant_team, ui, $offsetY="-40")
    UpdateRelStyle(agent, server, $offsetY="75")
    UpdateRelStyle(server, db, $offsetY="90")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

```mermaid
C4Container
    title Containers of Cloacina and the outside systems

    System_Ext(kafka, "Kafka", "Holds the topics that stream accumulators read.")
    System_Ext(kubernetes, "Kubernetes", "Runs the agents and the compiler of each tenant.")
    System_Ext(registry, "Crate and wheel indexes", "crates.io and a Python package index, or mirrors of them.")

    System_Boundary(cloacina, "Cloacina") {
        Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
        Container(server, "cloacina-server", "Rust, axum", "The HTTP and WebSocket API, a runner for each tenant, and the fleet control loops.")
        Container(compiler, "cloacina-compiler", "Rust, cargo, uv", "Builds the packages of one tenant.")
    }

    Rel(agent, kafka, "Reads topics", "Kafka protocol")
    Rel(server, kubernetes, "Starts and stops agents and compilers", "Kubernetes API")
    Rel(compiler, registry, "Downloads crates and wheels", "HTTPS")

    UpdateRelStyle(agent, kafka, $offsetY="-45")
    UpdateRelStyle(server, kubernetes, $offsetY="-45")
    UpdateRelStyle(compiler, registry, $offsetY="-45")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The database is a container of Cloacina, because Cloacina owns its schemas
and migrations; the PostgreSQL instance that holds it is the operator's. An
agent has no database connection: the server is the only process that writes
the state of an execution. The compiler connects with the build role of its
tenant, which reaches only that tenant's build tables. The server also
checks sign-ins with the OIDC identity provider. `cloacinactl` also
starts the server, the compiler and the daemon, and
`cloacinactl admin cleanup-events` connects to the database directly.

### The parts in more detail

Each of these pages has the C4 diagrams of one feature, down to its
components:

- [Task execution](../dispatcher-architecture/): the scheduler, the
  dispatcher and the runner.
- [The agent fleet](../../service/execution-agent-fleet/): how tasks run on
  agents.
- [Computation graph architecture](../architecture/): reactors on agents and
  the graph runner.
- [Packages and the FFI boundary](../packaging/): the compiler, the package
  registry, providers and how a package is loaded.
- [Multi-tenancy](../../service/multi-tenancy/) and
  [Secrets](../../service/secrets/): what a tenant owns, and how a secret
  reaches a task.
- [Embedded use](../../embed/): the library and the `cloaca` Python module,
  with no server.

To change a diagram, see [C4 diagrams](../../../contributing/c4-diagrams/).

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
- **DefaultDispatcher** hands each event to the one configured executor, by
  default **ThreadTaskExecutor**, which runs tasks in this process. See
  [Task execution](../dispatcher-architecture/).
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

`DefaultRunner` starts the scheduler loop, the cron and trigger scheduler, cron
recovery, the reconciler and the stale-claim sweeper as Tokio tasks. Each stops
on the shared shutdown signal, and `shutdown()` waits for them before it closes
the pool. The switches are on `DefaultRunnerConfig`; see the
[configuration reference](../../../reference/configuration/).

## Crate structure

The crates are listed in
[Repository structure](../../../contributing/repository-structure/). Two splits matter:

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

- [Task execution](../dispatcher-architecture/) · [Context](../context-management/) · [Packages and the FFI boundary](../packaging/) · [Computation graph architecture](../architecture/)
