---
title: "Database Backends"
description: "PostgreSQL and SQLite in Cloacina: how the backend is chosen, what only PostgreSQL gives, and how SQLite is set up"
sidebar:
  order: 25
---

Cloacina runs on PostgreSQL or SQLite. The database is the engine's only
coordination point: task state, claims, schedules and contexts live there.
The connection URL selects the backend when the program starts, and the
same code serves both; the URL forms and settings are in
[Configure a Database Connection URL](../../../how-to/embed/running-embedded-in-production/).

The `cloacina` crate builds both backends by default (features `postgres`
and `sqlite`). In a build with one of them, a URL of the other panics when
the database is opened. `cloacina-server` runs on PostgreSQL only: it
refuses any other database URL at start.

## What needs PostgreSQL

| | PostgreSQL | SQLite |
|---|---|---|
| Writers at the same time | many | one |
| Several runners on one database | yes | no |
| Tenants as schemas (`DefaultRunner::with_schema`) | yes | no |
| Per-tenant database users (`DatabaseAdmin`) | yes | no |
| `cloacina-server` | yes | no |

Give each `cloacina-server` deployment a PostgreSQL server of its own when you
can: see
[One PostgreSQL server for each deployment](../multi-tenancy/#one-postgresql-server-for-each-deployment).

Tenants, several runners and the server need PostgreSQL. SQLite fits one
process: development, tests, an embedded application, and the local daemon.

Why several runners need PostgreSQL: runners coordinate only through the
database, with atomic claims and heartbeats (see
[Horizontal Scaling](../horizontal-scaling/)). SQLite is a file on one host
with one writer at a time, so it cannot be the shared point for processes on
several hosts, and its single writer becomes the bottleneck first. Its pool
is fixed at 4 connections, with WAL and a 30-second busy timeout.

## Moving between backends

Cloacina has no tool to move data from one backend to the other.

## See also

- [Multi-Tenancy](../multi-tenancy/): schemas and per-tenant users.
