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
(when it has a DAL) and tells batch accumulators to flush.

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

## Where a firing runs

The reactor hands the snapshot to a `GraphExecutor`, the same kind of seam as
the task executor:

- **In process** (embedded, and the default): the compiled function runs in
  this process, with the lowest latency.
- **Fleet** (server): the executor sends the snapshot and the artifact digest
  of the owning package to a live agent and waits for the result. The
  accumulators, the reactor and the cache stay on the server; only the compute
  moves.

The fleet executor never runs a firing in the server process. A firing it
cannot send fails once with its reason. A firing that was sent and then timed
out or failed is not sent again, because the agent can have run it. The
reactor records each failed fire and fires again on its next input. A server
started with `--default-executor default` runs firings in process. For how an
agent runs a firing, see
[Graph firings](../../service/execution-agent-fleet/#graph-firings).

## The graph scheduler

`ComputationGraphScheduler` loads reactors and graphs and runs them. Embedded
graphs come from the macro inventory or the `EmbeddedGraph` wrapper; packaged
graphs come from the reconciler (see [Reconciler pipeline](../../service/reconciler-pipeline/)).

The hosts differ:

- **The server** runs one graph scheduler, with a DAL, shared by every tenant
  runner; reactors and accumulators are keyed by tenant and name. On
  PostgreSQL one replica owns each reactor through an advisory lock, taken
  before it spawns anything. An event that reaches another replica goes through
  the delivery outbox to the owner. When the owner dies, Postgres releases its
  locks and another replica takes the reactor. Each replica holds one database
  connection for its locks.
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

With a DAL, a restarted reactor restores its cache and works at once; it does
not wait for the accumulators, which load their own checkpoints and freshen the
cache as boundaries arrive. The firing is the unit of recovery, not the node: a
crash during a firing means the restarted reactor fires again from the saved
cache, so a node that writes to an outside system must be idempotent.

## See also

- [Accumulator design](../accumulator-design/) · [Trigger-less graphs](../trigger-less-graphs/) · [Subscription fan-out](../subscription-fan-out/)
- [Computation graph reference](../../../reference/computation-graphs/)
