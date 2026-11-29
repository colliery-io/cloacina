---
title: "Database Backends"
description: "PostgreSQL and SQLite in Cloacina: how the backend is chosen, what only PostgreSQL gives, and how SQLite is set up"
sidebar:
  order: 25
---

Cloacina runs on PostgreSQL or SQLite. The database is the engine's only
coordination point: task state, claims, schedules and contexts live there.

## Chosen by the URL

The backend is read from the connection URL when the program starts:

```rust
let runner = DefaultRunner::new("postgres://user:pass@localhost:5432/mydb").await?;
let runner = DefaultRunner::new("sqlite://myapp.db").await?;
let runner = DefaultRunner::new("sqlite://:memory:").await?; // tests
```

`postgres://` and `postgresql://` select PostgreSQL; `sqlite://`, a file path
or `:memory:` select SQLite. The same binary and the same code serve both.

The `cloacina` crate builds both backends by default (features `postgres`
and `sqlite`). A build with one of them leaves out the other's driver:

```toml
cloacina = { version = "0.12", default-features = false, features = ["postgres", "macros"] }
```

In such a build a URL of the other backend panics when the database is
opened. `cloacina-server` is built with PostgreSQL only by default.

## What needs PostgreSQL

| | PostgreSQL | SQLite |
|---|---|---|
| Writers at the same time | many | one |
| Several runners on one database | yes | no |
| Tenants as schemas (`DefaultRunner::with_schema`) | yes | no |
| Per-tenant database users (`DatabaseAdmin`) | yes | no |
| `cloacina-server` | yes | no (default build) |

Tenants, several runners and the server need PostgreSQL. SQLite fits one
process: development, tests, an embedded application, and the local daemon.

Why several runners need PostgreSQL: runners coordinate only through the
database, with atomic claims and heartbeats (see
[Horizontal Scaling](../horizontal-scaling/)). SQLite is a file on one host
with one writer at a time, so it cannot be the shared point for processes on
several hosts, and its single writer becomes the bottleneck first.

## SQLite settings

Cloacina sets SQLite up itself, on every connection
(`crates/cloacina/src/database/connection/mod.rs`):

- `PRAGMA journal_mode=WAL`: readers go on while a write runs.
- `PRAGMA busy_timeout=30000`: a writer waits up to 30 seconds for the lock
  instead of failing at once.
- A pool of 4 connections. `:memory:` is backed by a temporary file, so
  every connection of the pool sees the same database.

Query parameters in a `sqlite://` URL are not read: Cloacina logs a warning
and drops them. The path after `sqlite://` is the file name.

## Moving between backends

Cloacina has no tool to move data from one backend to the other. Start the
new backend empty, and move the data your application needs through your own
code.

## See also

- [Multi-Tenancy](../multi-tenancy/): schemas and per-tenant users.
- [Workflow Performance and Design Trade-offs](../../embed/performance/): what the single SQLite writer means for throughput.
- [DatabaseAdmin API Reference](../../../reference/database-admin/)
