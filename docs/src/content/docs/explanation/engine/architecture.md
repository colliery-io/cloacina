---
title: "Computation Graph Architecture"
description: "Why computation graphs are a separate execution model, how accumulators, the reactor and the graph scheduler work, and where a firing runs"
sidebar:
  order: 10
---

A computation graph is the second execution model of Cloacina, next to the
workflow. A graph is event-driven and in process: accumulators feed a cache, a
reactor decides when to fire, and one compiled function runs the whole graph.

## Why a separate model

The workflow model coordinates through the database: claims, heartbeats and
polling. That is right for discrete work that can be retried and spread over
many processes. It is wrong for a decision that must see the latest value of
several live streams each time one of them changes:

- The work starts from data, not from a schedule, so there is nothing to claim.
- The reactor runs for as long as the process runs; it is not a run with an end.
- A database polling interval is too slow a floor for the latency.
- The inputs must be read together at the moment of the decision, not spread
  over separate tasks.

| | Computation graph | Workflow |
|---|---|---|
| Unit of execution | One traversal of a compiled function | One task, walked by the scheduler |
| Started by | A boundary arriving and the reaction criteria | A call, a cron schedule or a trigger |
| State | Input cache and dirty flags, in memory, saved after each firing | Context rows in the database |
| Routing | Rust enums compiled to match arms | Task dependencies resolved at run time |
| Lifetime | Reactor and accumulators run until shutdown | One execution, start to end |
| Recovery | Restore the cache and continue | Retry the failed task |

## The parts

```text
 source        source        source
   │             │             │
   ▼             ▼             ▼
accumulator   accumulator   accumulator      long-lived Tokio tasks
   │             │             │
   └─────────────┼─────────────┘  boundary channel
                 ▼
              reactor                         long-lived Tokio task
        input cache, dirty flags,
        reaction criteria
                 │  criteria met
                 ▼
         graph function(snapshot)              runs to completion
```

**Accumulators**, one per source, each with its own event loop. It reads its
socket (WebSocket or channel pushes) and, for stream and polling accumulators,
an event source; it calls `process()` and sends each `Some(boundary)` to the
reactor. It knows nothing of the other accumulators or of the graph. See
[Accumulator design](../accumulator-design/).

**The reactor**, one per reactor declaration. It owns the input cache (the last
boundary per source) and one dirty flag per source. One Tokio task receives
boundaries, updates the cache and sets the dirty flag. A second task checks the
criteria and runs the firing:

- `when_any` fires when any flag is set.
- `when_all` fires when every flag is set. The flags are seeded with every
  expected source, so the reactor does not fire before each source has sent a
  boundary once.

On a firing the reactor takes a snapshot of the cache, clears the flags and
calls the graph function. After a firing that completes, it saves the cache
(when it has a state store).

**The graph function.** The `#[computation_graph]` macro resolves the node
topology at compile time and emits one async function. There is no graph walker
at run time. The reactor stays simple (a cache, flags and a call); the routing
lives in generated code.

Several graphs can subscribe to one reactor by name, from the same package or
from other packages. On a firing the reactor runs every subscribed graph at the
same time on the same snapshot. One graph that fails does not stop the others.

## Input strategy

Boundaries keep arriving while a firing runs. With `latest`, the cache has one
slot per source and a new boundary replaces the old one: when 10 boundaries
arrive during one firing, the next firing sees the tenth. That is right when an
old intermediate value has no worth. With `sequential`, each source has a queue
in arrival order and there is one firing per boundary; none is skipped, and the
queue grows when firings are slower than input. See
[Using the sequential input strategy](../../../how-to/computation-graphs/sequential-strategy/).

The latency floor of a firing is set by the channel hops (accumulator socket,
merge channel, boundary channel, reactor) and the Tokio wakeups between them,
not by the work in `process()` or in the nodes. A larger channel buffer does
not raise throughput; it lets a slow reactor fall further behind before the
producer sees back-pressure.

## Where a reactor runs

A reactor, its accumulators and the graphs bound to it always run together in
one process. A firing is a call of the compiled function in that process.

- **Embedded:** in your process.
- **A server:** in one long-lived worker process on an agent of the tenant.
  The server gives each reactor to one agent, with an epoch, and stores the
  checkpoints that the agent sends. Nothing of a reactor loads in the server.
  See [Reactors on agents](../../service/execution-agent-fleet/#reactors-on-agents).
- **A server with `--single-trust`:** in the server process.

## A reactor on an agent

The diagrams below show a reactor of a server that runs no tenant code, in
the [C4 model](https://c4model.com/): first the containers that take part,
then the components of the worker. The containers of the whole system are in
[The system](../architecture-overview/#the-system).

### Containers

```mermaid
C4Container
    title Containers of a reactor on an agent

    System_Ext(kafka, "Kafka", "Holds the topics that stream accumulators read.")

    System_Boundary(cloacina, "Cloacina") {
        Container(worker, "cloacina-agent __worker", "Rust", "Runs one reactor, its accumulators and its graphs while the agent owns the reactor.")
        Container(agent, "cloacina-agent", "Rust", "Starts one worker for each reactor that it owns, and sends the checkpoints of the worker.")
        Container(server, "cloacina-server", "Rust, axum", "Gives each reactor to one agent, and stores a checkpoint only from the owner at the current epoch.")
        ContainerDb(tenant_schema, "Tenant schema", "PostgreSQL schema", "Holds reactor_checkpoints: the last checkpoint of each reactor, with an epoch of its own.")
        ContainerDb(cloacina_global, "cloacina_global", "PostgreSQL schema", "Holds reactor_assignments: the owner agent and the epoch of each reactor.")
    }

    Rel(worker, kafka, "Reads topics, commits offsets", "Kafka protocol")
    Rel(agent, worker, "Starts it, writes events, reads checkpoints", "Pipes")
    Rel(agent, server, "Gets the start and the events, sends checkpoints", "HTTP, WebSocket")
    Rel(server, cloacina_global, "Sets and checks the owner agent and the epoch", "SQL")
    Rel(server, tenant_schema, "Stores the checkpoint and the firings", "SQL")

    UpdateRelStyle(worker, kafka, $offsetX="10", $offsetY="-50")
    UpdateRelStyle(agent, worker, $offsetY="60")
    UpdateRelStyle(agent, server, $offsetX="-60", $offsetY="-90")
    UpdateRelStyle(server, cloacina_global, $offsetX="60", $offsetY="10")
    UpdateRelStyle(server, tenant_schema, $offsetX="-90", $offsetY="10")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The worker is the agent binary, started as a child process. It has no
database connection and no API key: the agent does each request to the
server. The start of a reactor and each event for one of its accumulators
are rows of the delivery outbox, which the server pushes on the delivery
WebSocket of the owner agent. The start carries the epoch and the last
stored checkpoint. Kafka is there when a package uses
`cloacina-provider-kafka`; the provider is loaded in the worker.

The owner agent and the epoch of a reactor are in one row of
`reactor_assignments`. Each placement of the reactor raises the epoch by
one. The row of `reactor_checkpoints` has an epoch of its own, because the
two tables are in two schemas and one transaction cannot hold both. The
server raises it to the epoch of a start before it reads the checkpoint for
that start, and it does not store a checkpoint of a lower epoch. The status
that `GET /v1/health/reactors` shows is the last report of the worker, in
the row of `reactor_assignments`. For the rules of placement and failover,
see [Reactors on agents](../../service/execution-agent-fleet/#reactors-on-agents).

### Components of the worker

The first diagram shows how an event becomes a firing. The second shows how
the state becomes a checkpoint.

```mermaid
C4Component
    title Components of the worker of a reactor, from an event to a firing

    System_Ext(kafka, "Kafka", "Holds the topics that stream accumulators read.")
    Container(agent, "cloacina-agent", "Rust", "Starts the worker, and hands it the events that the server sends.")

    Container_Boundary(worker, "cloacina-agent __worker") {
        Component(accumulator, "Accumulator", "Rust, Tokio task", "Reads one source, and makes a boundary from each event.")
        Component(run_reactor_job, "run_reactor_job", "Rust", "Loads the packages of the job, then applies each control line of the agent.")
        Component(scheduler, "ComputationGraphScheduler", "Rust", "Spawns the accumulators and the reactor of the packages.")
        Component(reactor, "Reactor", "Rust, Tokio task", "Holds the input cache and the dirty flags, and decides when to fire.")
        Component(graph_fn, "CompiledGraphFn", "Rust", "Runs each graph that is bound to the reactor on one snapshot of the cache.")
    }

    Rel(accumulator, kafka, "Reads a topic", "Kafka protocol")
    Rel(agent, run_reactor_job, "Writes the job and the control lines", "stdin")
    Rel(run_reactor_job, accumulator, "Hands an injected event")
    Rel(run_reactor_job, scheduler, "Loads each package")
    Rel(scheduler, reactor, "Spawns")
    Rel(accumulator, reactor, "Sends a boundary")
    Rel(reactor, graph_fn, "Calls with the snapshot")

    UpdateRelStyle(accumulator, kafka, $offsetX="10", $offsetY="-50")
    UpdateRelStyle(agent, run_reactor_job, $offsetX="10", $offsetY="-50")
    UpdateRelStyle(run_reactor_job, accumulator, $offsetX="-35", $offsetY="-65")
    UpdateRelStyle(run_reactor_job, scheduler, $offsetX="-35", $offsetY="-65")
    UpdateRelStyle(scheduler, reactor, $offsetX="40", $offsetY="-10")
    UpdateRelStyle(reactor, graph_fn, $offsetX="-20", $offsetY="70")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

There is one `Accumulator` for each source of the reactor, and the
scheduler spawns each of them. An injected event and a command (fire, pause,
resume) go through the `EndpointRegistry` of the worker to the accumulator
or to the reactor. An accumulator with no stream source reads only injected
events. The state store of the scheduler is the `MemoryStateStore` of the
next diagram.

```mermaid
C4Component
    title Components of the worker of a reactor, the checkpoint

    System_Ext(kafka, "Kafka", "Holds the topics that stream accumulators read.")
    Container(agent, "cloacina-agent", "Rust", "Sends each checkpoint to the server with the epoch, and tells the worker when it is stored.")

    Container_Boundary(worker, "cloacina-agent __worker") {
        Component(accumulator, "Accumulator", "Rust, Tokio task", "Reads one source, and makes a boundary from each event.")
        Component(run_reactor_job, "run_reactor_job", "Rust", "Writes all the state as one checkpoint after a write, at most one each 500 ms.")
        Component(reactor, "Reactor", "Rust, Tokio task", "Holds the input cache and the dirty flags, and decides when to fire.")
        ComponentDb(store, "MemoryStateStore", "Rust, in memory", "Holds the state of the reactor and of each accumulator.")
    }

    Rel(accumulator, kafka, "Commits offsets", "Kafka protocol")
    Rel(run_reactor_job, agent, "Writes a checkpoint, reads the answer", "Pipes")
    Rel(run_reactor_job, accumulator, "Tells a source what is stored")
    Rel(accumulator, store, "Saves its state")
    Rel(run_reactor_job, store, "Takes a StateSnapshot")
    Rel(reactor, store, "Saves the cache, the queue and each firing")

    UpdateRelStyle(accumulator, kafka, $offsetX="10", $offsetY="-50")
    UpdateRelStyle(run_reactor_job, agent, $offsetX="10", $offsetY="-50")
    UpdateRelStyle(run_reactor_job, accumulator, $offsetX="-40", $offsetY="-65")
    UpdateRelStyle(reactor, store, $offsetX="40", $offsetY="10")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The worker stores nothing that stays: `MemoryStateStore` is lost with the
process. The stored checkpoint is the row of `reactor_checkpoints` in the
tenant schema, and a worker that starts gets it in its job. The worker does
not know the owner agent, and it does not send the epoch: the agent adds
the epoch of its start to each checkpoint. The firings since the checkpoint
before go with a checkpoint, and the server writes them to the tenant
schema. The agent acks an injected event only after the server stored a
checkpoint that covers it.

## The graph scheduler

`ComputationGraphScheduler` loads reactors and graphs and runs them. Embedded
graphs come from the macro inventory or the `EmbeddedGraph` wrapper; packaged
graphs come from the reconciler (see [Reconciler pipeline](../../service/reconciler-pipeline/)).

The hosts differ:

- **A worker of an agent** runs one graph scheduler for one reactor. Its
  state store is in memory, and the agent sends all of it to the server as
  one checkpoint.
- **A server with `--single-trust`** runs one graph scheduler, with a DAL,
  shared by every tenant runner; reactors and accumulators are keyed by tenant
  and name. On PostgreSQL one replica owns each reactor through an advisory
  lock, taken before it spawns anything. An event that reaches another replica
  goes through the delivery outbox to the owner. When the owner dies, Postgres
  releases its locks and another replica takes the reactor. Each replica holds
  one database connection for its locks.
- **The embedded wrapper** runs a graph scheduler with no DAL, so the cache and
  the checkpoints are not saved.
- **The daemon** has no graph scheduler.

### Health

The reactor gates its start on the health of its accumulators: it goes from
`Warming` (receives, does not fire) to `Live` only when every expected
accumulator is healthy, so a graph does not fire on incomplete input at start.
A reactor that loses an accumulator after it was live is `Degraded` and fires
on the last cached value of that source. See
[Monitoring computation graph health](../../../how-to/computation-graphs/computation-graph-health/).

### Supervision

The graph scheduler checks its graphs every 5 seconds and restarts what has
stopped. The loop runs when the scheduler is set on a `DefaultRunner`
(`set_graph_scheduler`); `shutdown_all` stops it.

- An accumulator that panicked or exited is restarted in place. The reactor and
  the other accumulators go on.
- A reactor that panicked takes down its whole graph. The scheduler spawns it
  again from its declaration, with new channels, and restores the cache from the
  DAL.

A restart waits with an exponential backoff from 1 second up to 60 seconds.
After 5 failures in a row the component is marked failed and not restarted.
Sixty seconds of healthy running resets the count. Restarts are written to the
DAL. The embedded wrapper (`EmbeddedGraph`) does not run this check.

## Recovery

With a state store, a restarted reactor restores its cache and works at once; it does
not wait for the accumulators, which load their own checkpoints and freshen the
cache as boundaries arrive. The firing is the unit of recovery, not the node: a
crash during a firing can mean that the restarted reactor fires again from the saved
cache, so a node that writes to an outside system must be idempotent. A firing that
ended with an error is over: a restart does not fire it again.

A reactor and its graphs can come from different packages, which load one after
the other. A reactor that starts during a load of packages fires when the load
ends, so each graph that loaded gets the saved events. A graph that does not load
does not stop the reactor. The steps for a program that loads the graphs itself are
in [Crash recovery](../../../how-to/computation-graphs/sequential-strategy/#crash-recovery).

## See also

- [Accumulator design](../accumulator-design/) · [Trigger-less graphs](../trigger-less-graphs/) · [Subscription fan-out](../subscription-fan-out/)
- [Computation graph reference](../../../reference/computation-graphs/)
