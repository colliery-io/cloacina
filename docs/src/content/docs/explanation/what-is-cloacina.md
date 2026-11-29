---
title: "What is Cloacina?"
description: "One engine, run as a library or as a service; its primitives and how they relate; where it fits and where it does not."
sidebar:
  order: 11
---

Cloacina is a workflow orchestration engine for Rust and Python. It runs
durable workflows of tasks, with retries and recovery, and in-process
computation graphs that react to events. Its one hard dependency is a
database, PostgreSQL or SQLite. It needs no broker, no queue and no
coordinator.

## One engine, two ways to run it

- **[Embed the library](../../embed/).** Add `cloacina` (Rust) or `cloaca`
  (Python) to your application and run workflows in its process, against a
  database you already run.
- **[Run the service](../../service/).** Run `cloacina-server` for many
  tenants, with an HTTP and WebSocket API, a web UI and horizontal scale. You
  ship workflows to it as `.cloacina` packages; `cloacina-compiler` builds
  them and `cloacina-agent` runs their tasks.

The library is the engine. The server is built on it, not the other way
round. So embedding is a full way to run Cloacina in production, not a
reduced mode, and you do not have to move to the server as you grow.

The two ways have different trust models. Embedded, the workflows are the
host application's own code and nothing is checked. The server assumes
tenants and package authors it does not trust. See
[Security Model](../service/security-model/).

## The primitives

- **Task.** One unit of work: a function that reads and writes a context.
  The engine claims, runs and records one task at a time.
- **Context.** The key/value state that flows from a task to the tasks that
  depend on it.
- **Workflow.** A DAG of tasks, stored in the database. It survives restarts,
  retries failed tasks and recovers tasks whose runner died. One run of a
  workflow is an **execution**. See [Workflows](../primitives/workflows/).
- **Computation graph** ("graph"). A DAG whose whole run, a **traversal**, is
  the unit of scheduling. Its nodes run together in memory, with no database
  write between them. See
  [Computation Graphs](../primitives/computation-graphs/).
- **Trigger.** A source that starts a workflow: a cron schedule, or a poll
  function.
- **Accumulator.** An adapter that reads a source (a stream, a polled query,
  pushed events) and emits the events a graph reacts to.
- **Reactor.** Watches one or more accumulators and starts a traversal of its
  graph when its criteria are met.

```
 Trigger ──────────────────────────────▶ Workflow (tasks)

 Accumulator ──events──▶ Reactor ──fires──▶ Computation graph
```

The two compose: a workflow can subscribe to a reactor's firings, and a task
can invoke a graph. The [Glossary](../../reference/glossary/) defines each
term.

## Workflow or graph

- Choose a **workflow** for work that must survive a restart and recover from
  a failure: ETL, background work, integrations. Each task boundary is a
  database write.
- Choose a **graph** for low-latency processing of a stream. A traversal does
  not persist between nodes, so a crash loses the traversal in flight.

## Where Cloacina fits

- Multi-step work whose steps depend on each other, must retry, and must not
  be lost.
- Teams that want orchestration inside their own process, or teams that want
  a self-hosted service.
- Rust or Python code. The Python package `cloaca` is the same engine through
  bindings.
- A platform for several teams: the server gives each tenant its own schema,
  API keys, packages and agents.

## Where it does not fit

- **No-code scheduling.** Workflows are code. The web UI runs and observes
  them; it does not draw them.
- **Exactly-once execution.** Cloacina runs a task at least once. A task can
  run again after a crash or a lost claim, so tasks must be idempotent.
- **Tenants or several runners on SQLite.** Multi-tenancy and horizontal
  scaling need PostgreSQL. See [Database Backends](../service/database-backends/).
- **Untrusted packages with no isolation work.** The server runs tenant code
  on that tenant's agents and compiler only. The compiler is not a sandbox:
  run one compiler per tenant. See
  [Security Model](../service/security-model/#the-compiler-threat-model).

## Which way to start

| You want to | Start with | Database |
|---|---|---|
| Run workflows inside one Rust or Python application | [Embed the library](../../embed/) | SQLite or PostgreSQL |
| Run packages on one machine, for one user | `cloacinactl daemon` ([Running the Daemon](../../how-to/embed/running-the-daemon/)) | SQLite |
| Serve several tenants with an API and a UI | [Run the service](../../service/) | PostgreSQL |

A `.cloacina` package runs on the daemon and on the server, and both use the
same primitives.
