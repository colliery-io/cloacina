---
title: "Computation Graph Architecture"
description: "Why computation graphs are a separate execution model, how accumulators, the reactor and the graph scheduler work, and where a firing runs"
sidebar:
  order: 10
---

A computation graph is the second execution model of Cloacina, next to the
workflow. A workflow is database-backed: its tasks are claimed, retried and
spread across runners. A graph is event-driven and in process: accumulators feed
a cache, a reactor decides when to fire, and one compiled function runs the
whole graph. This page explains why the two models are separate and how a graph
runs.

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

A computation graph is built for this shape: several independent streams,
joined into one snapshot, run as one compiled function.

| | Computation graph | Workflow |
|---|---|---|
| Unit of execution | One traversal of a compiled function | One task, walked by the scheduler |
| Started by | A boundary arriving and the reaction criteria | A call, a cron schedule or a trigger |
| State | Input cache and dirty flags, in memory, saved after each firing | Context rows in the database |
| Routing | Rust enums compiled to match arms | Task dependencies resolved at run time |
| Lifetime | Reactor and accumulators run until shutdown | One execution, start to end |
| Recovery | Restore the cache and continue | Retry the failed task |

A node is not a task, and a traversal is not an execution. The
[reactor](../../primitives/computation-graphs/reactor/) is a kind of trigger:
where a workflow trigger polls or follows a cron expression, a reactor reads
accumulator boundaries and fires a graph when its criteria are met.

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

**Accumulators**, one per source. Each has its own event loop. It reads raw
bytes from its socket (WebSocket or channel pushes) and, for stream and polling
accumulators, from an event source. It calls `process()`, and sends each
`Some(boundary)` to the reactor. An accumulator knows nothing of the other
accumulators or of the graph. See [Accumulator design](../accumulator-design/).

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
(when it has a DAL) and tells batch accumulators to flush.

**The graph function.** The `#[computation_graph]` macro resolves the node
topology at compile time and emits one async function. There is no graph walker
at run time. The reactor stays simple (a cache, flags and a call); the routing
lives in generated code.

Several graphs can subscribe to one reactor by name, from the same package or
from other packages. On a firing the reactor runs every subscribed graph at the
same time on the same snapshot. One graph that fails does not stop the others.

## Input strategy

Boundaries keep arriving while a firing runs. The input strategy says what
happens to them:

| Strategy | Cache | Result |
|---|---|---|
| `latest` | One slot per source; a new boundary replaces the old one | The next firing sees the newest value; values between two firings are not seen |
| `sequential` | A queue per source, in arrival order | One firing per boundary; none is skipped, and the queue grows when firings are slower than input |

`latest` is right when an old intermediate value has no worth. With
`latest`, when 10 boundaries arrive during one firing, the next firing sees the
tenth. See [Using the sequential input strategy](../../../how-to/computation-graphs/sequential-strategy/).

The latency floor of a firing is set by the channel hops (accumulator socket,
merge channel, boundary channel, reactor) and the Tokio wakeups between them, not
by the work in `process()` or in the nodes. More work per node changes the
latency only when it is large next to the cost of those hops. A larger channel
buffer does not raise throughput; it lets a slow reactor fall further behind
before the producer sees back-pressure.

## Where a firing runs

The reactor does not fix where the graph runs. It hands the snapshot to a
`GraphExecutor`, the same kind of seam as the task executor:

- **In process** (embedded, and the default). The executor calls the compiled
  function in this process. This has the lowest latency and no network hop.
- **Fleet** (server). `cloacina-server` installs a fleet executor. It finds the
  package that owns the graph and sends the snapshot and the artifact digest of
  the package to a live agent, then waits for the result. The accumulators, the
  dirty flags, the reactor and the cache stay on the server; only the compute
  moves.

The fleet executor never runs a firing in the server process. A firing it
cannot send fails once with its reason: no owning package, no active artifact,
no live agent with room in the tenant (the reason starts with "no agent"), a
packet the agent refuses, or an enqueue error. A firing that was sent and then
timed out or failed is not sent again, because the agent can have run it. In
each case the reactor records a failed fire, with the reason, in its recent
fires (`GET /v1/health/reactors/{name}/fires`, field `error`), and fires again on
its next input. A server started with `--default-executor default` runs firings
in process.

By default an agent runs a firing in its own process, with the package loaded
one time. With `--fleet-graph-firings worker` each firing runs in a worker
process with a memory limit and a time limit, and a firing over its memory limit
fails alone. The first firing of a graph version on an agent pays for the start
of the worker and the load of the package; a
[warm worker](../../service/execution-agent-fleet/#warm-workers) keeps the
package loaded. The reactor waits for each firing before the next. See
[Worker processes and limits](../../service/execution-agent-fleet/#worker-processes-and-limits).

## The graph scheduler

`ComputationGraphScheduler` loads reactors and graphs and runs them. Embedded
graphs come from the macro inventory or the `EmbeddedGraph` wrapper; packaged
graphs come from the reconciler (see [Reactor lifecycle](../reactor-lifecycle/)).

To load a reactor, the scheduler creates the boundary and shutdown channels,
spawns each accumulator from its factory, wires the health channels, creates the
reactor, and registers the WebSocket endpoints of the accumulators and the
reactor.

The server and the daemon differ:

- **The server** runs one graph scheduler, with a DAL, shared by every tenant
  runner; reactors and accumulators are keyed by tenant and name. On
  PostgreSQL each reactor is owned by one server replica: the replica takes a
  Postgres advisory lock for the reactor before it spawns anything. Other
  replicas do not run it; an event that reaches a replica that does not own the
  reactor goes through the delivery outbox to the owner. When the owner dies,
  its session ends, Postgres releases its locks, and another replica takes the
  reactor. Each replica holds one database connection for its locks.
- **The embedded wrapper** runs a graph scheduler with no DAL, so the cache and
  the checkpoints are not saved.
- **The daemon** has no graph scheduler.

### Health

The reactor gates its start on the health of its accumulators:

| Reactor state | Meaning |
|---|---|
| `Starting` | Loading the cache, spawning accumulators |
| `Warming` | Some accumulators are healthy; it receives but does not fire |
| `Live` | All accumulators are healthy; it fires on its criteria |
| `Degraded` | An accumulator disconnected after it was live; it fires on the last cached value of that source |

`Warming` to `Live` needs every expected accumulator healthy, so a graph does
not fire on incomplete input at start. Five saves of the cache that fail in a row
also move the reactor to `Degraded`.

### Supervision

The graph scheduler checks its graphs every 5 seconds and restarts what has
stopped. The loop starts when the scheduler is set on a `DefaultRunner`
(`set_graph_scheduler`), so it runs on the server and in an embedded
application with a runner; `shutdown_all` stops it.

- An accumulator that panicked or exited is restarted in place. The reactor and
  the other accumulators go on.
- A reactor that panicked takes down its whole graph. The scheduler spawns it
  again from its declaration, with new channels, and restores the cache from the
  DAL.

A restart waits with an exponential backoff from 1 second up to 60 seconds.
After 5 failures in a row the component is marked failed and not restarted.
Sixty seconds of healthy running resets the count. Restarts are written to the
DAL. The embedded wrapper (`EmbeddedGraph`) does not run this check.

### Operator commands

The reactor takes manual commands over its WebSocket endpoint
(`/v1/ws/reactor/{name}`): `ForceFire` (fire now on the current cache),
`FireWith` (replace the cache and fire), `GetState`, `Pause` (boundaries still
reach the cache, the criteria are not checked) and `Resume`. Manual fire is also
on REST. See [Manually driving graph surfaces](../../../how-to/computation-graphs/drive-graph-surfaces-manually/).

## Recovery

With a DAL, a restarted reactor restores its cache and works at once from the
last saved state. Accumulators restart on their own: each loads its checkpoint
and freshens the cache as boundaries arrive. The reactor does not wait for them
to catch up.

The firing is the unit of recovery, not the node. A crash during a firing means
the restarted reactor fires again from the saved cache, so a node that writes to
an outside system must be idempotent.

## See also

- [Accumulator design](../accumulator-design/): the accumulator types and their
  state.
- [Reactor lifecycle](../reactor-lifecycle/): how reactors are loaded and
  unloaded.
- [Trigger-less graphs](../trigger-less-graphs/): graphs that a workflow task
  calls.
- [Subscription fan-out](../subscription-fan-out/): workflows that start from a
  reactor firing.
- [Packages and the FFI boundary](../packaging/): how packaged graphs are loaded.
- [Computation graph reference](../../../reference/computation-graphs/).
