---
title: "Workflow Performance and Design Trade-offs"
description: "Why task size, dependency structure, context size, concurrency and the database backend shape the throughput of a workflow"
sidebar:
  order: 40
---

How you cut work into tasks, how the tasks depend on each other and how much
data the context carries decide a workflow's throughput more than any
setting. Pool sizes and concurrency limits matter only once the design
exposes its parallelism and keeps its context small. The settings are in
[Performance Optimization](../../../how-to/embed/running-embedded-in-production/).

## Task size

Each task is scheduled, claimed, run, and has its output context written to
the database. That cost is fixed: a task that handles one item pays as much
as a task that handles a thousand.

- **Too small.** With thousands of tiny tasks the engine spends most of its
  time scheduling and writing, not on your work.
- **Too large.** One huge task gives up parallelism and cheap restarts. A
  failure late in it runs all of it again.

When the work per item is small, handle many items in one task, in a loop.

## Dependencies and parallelism

A task runs as soon as its declared dependencies are done, and tasks with no
dependency between them run at the same time, up to `max_concurrent_tasks`.
A dependency a task does not need puts two tasks in a row that could run
side by side. Declare only the dependencies a task needs.

## Context size

The context is written at each task boundary, so an execution can recover
after a failure. That write costs in proportion to the context's size, and
every boundary pays it, also for tasks that never read the data. Pass
references (a file path, an object-store key, a row range) and summaries,
not bulk data. By default a context above 1 MiB logs a warning and one above
16 MiB fails the task.

## Concurrency

`max_concurrent_tasks` (default 4) is how many tasks one runner runs at the
same time. CPU-bound tasks gain little past the number of cores. I/O-bound
tasks spend most of their time waiting, so they can use more slots than
there are cores.

## SQLite and PostgreSQL

SQLite has one writer at a time. Cloacina turns on WAL and a 30-second busy
timeout on each connection, which lets readers run during a write and makes
a writer wait for the lock instead of failing. It does not remove the single
writer: every task write takes the one lock, so more slots soon stop adding
throughput. SQLite fits one process and modest write load.

PostgreSQL lets many writers run at the same time, so it holds throughput
at higher concurrency and is the backend for several runners and for the
server. See [Database Backends](../../service/database-backends/).

To measure, run the benchmark programs in `examples/performance/` (`simple`,
`pipeline`, `parallel`) with `--release`; each prints workflows per second.

## See also

- [Performance Optimization](../../../how-to/embed/running-embedded-in-production/): pool sizes and `DefaultRunnerConfig`.
- [Computation Graph Performance](../../engine/architecture/): measured latency and throughput of graphs.
