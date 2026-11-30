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

- **[Embed the library](../../tutorials/embed/).** Add `cloacina` (Rust) or `cloaca`
  (Python) to your application and run workflows in its process, against a
  database you already run.
- **[Run the service](../../tutorials/service/).** Run `cloacina-server` for many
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

The [Glossary](../../reference/glossary/) defines each term: task, context,
workflow (one run is an **execution**), computation graph (one run is a
**traversal**), trigger, accumulator and reactor.

```
 Trigger ──────────────────────────────▶ Workflow (tasks)

 Accumulator ──events──▶ Reactor ──fires──▶ Computation graph
```

The two compose: a workflow can subscribe to a reactor's firings, and a task
can invoke a graph.

## Workflow or graph

- Choose a **[workflow](../primitives/workflows/)** for work that must
  survive a restart and recover from a failure: ETL, background work,
  integrations. Each task boundary is a database write.
- Choose a **[graph](../primitives/computation-graphs/)** for low-latency
  processing of a stream. Its nodes run together in memory and a traversal
  does not persist between nodes, so a crash loses the traversal in flight.

## Where Cloacina fits

Multi-step work in Rust or Python whose steps depend on each other, must
retry and must not be lost; run in your own process, or as a self-hosted
service for several teams.

### Where it does not fit

- **No-code scheduling.** Workflows are code. The web UI runs and observes
  them; it does not draw them.
- **Exactly-once execution.** Cloacina runs a task at least once. A task can
  run again after a crash or a lost claim, so tasks must be idempotent.
- **Tenants or several runners on SQLite.** Multi-tenancy and horizontal
  scaling need PostgreSQL. See [Database Backends](../service/database-backends/).
- **Untrusted packages with no isolation work.** The server runs tenant code
  on that tenant's agents and compiler only. The compiler is not a sandbox:
  run one compiler per tenant. See
  [Running the Compiler](../../how-to/service/running-the-compiler/#threat-model).

## Which way to start

| You want to | Start with | Database |
|---|---|---|
| Run workflows inside one Rust or Python application | [Embed the library](../../tutorials/embed/) | SQLite or PostgreSQL |
| Run packages on one machine, for one user | `cloacinactl daemon` ([Running the Daemon](../../how-to/embed/running-the-daemon/)) | SQLite |
| Serve several tenants with an API and a UI | [Run the service](../../tutorials/service/) | PostgreSQL |

A `.cloacina` package runs on the daemon and on the server, and both use the
same primitives.
