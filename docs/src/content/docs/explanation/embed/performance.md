---
title: "Workflow Performance and Design Trade-offs"
description: "Why task size, dependency structure, context size, concurrency and the database backend shape the throughput of a workflow"
sidebar:
  order: 40
---

How you cut work into tasks, how the tasks depend on each other and how much
data the context carries decide a workflow's throughput more than any
setting. This page explains why. The settings themselves are in
[Performance Optimization](../../../how-to/embed/performance-optimization/).

## Task size

Each task is scheduled, claimed, run, and has its output context written to
the database. That cost is fixed: a task that handles one item pays as much
as a task that handles a thousand.

- **Too small.** With thousands of tiny tasks the engine spends most of its
  time scheduling and writing, not on your work.
- **Too large.** One huge task gives up parallelism and cheap restarts. A
  failure late in it runs all of it again, and the scheduler has nothing to
  spread across slots.

Make tasks large enough to pay off the fixed cost and small enough to run in
parallel and restart cheaply. When the work per item is small, handle many
items in one task, in a loop.

## Dependencies and parallelism

A task runs as soon as its declared dependencies are done. Tasks with no
dependency between them can run at the same time, up to
`max_concurrent_tasks`. So the shape of the graph sets how much parallelism
there is.

A dependency a task does not need puts two tasks in a row that could run
side by side. Declare only the dependencies a task needs: independent fetch
steps are siblings with no edge between them, and meet only at the step that
needs all their outputs.

## Context size

The context is written at each task boundary, so an execution can recover
after a failure. That write costs in proportion to the context's size, and
it happens many times over the life of an execution.

So the context is the wrong place for bulk data: every boundary pays to
serialize and store it, also for tasks that never read it. Pass references
(a file path, an object-store key, a row range) and summaries, and keep the
data in a store built for it. By default a context above 1 MiB logs a
warning and one above 16 MiB fails the task.

## Concurrency

`max_concurrent_tasks` (default 4) is how many tasks one runner runs at the
same time.

- **CPU-bound tasks** gain little past the number of cores.
- **I/O-bound tasks** (queries, API calls) spend most of their time waiting,
  so they can use more slots than there are cores.
- **On SQLite** every write takes the database's one write lock, so more
  slots soon stop adding throughput: the tasks wait on the lock.

## SQLite and PostgreSQL

SQLite has one writer at a time. Cloacina turns on WAL and a 30-second busy
timeout on each connection, which lets readers run during a write and makes
a writer wait for the lock instead of failing. It does not remove the single
writer. SQLite fits one process and modest write load.

PostgreSQL lets many writers run at the same time, so it holds throughput
at higher concurrency and is the backend for several runners and for the
server. See [Database Backends](../../service/database-backends/).

## Design first, then settings

The main costs are structural: a fixed cost per task and a write per context.
Pool sizes and concurrency limits matter only once the design exposes its
parallelism and keeps its context small.

## Measure it

`examples/performance/` holds three benchmark programs that run a batch of
workflows on a `DefaultRunner` and print workflows per second: `simple` (one
task), `pipeline` (three tasks in a row) and `parallel` (a fan-out of three
tasks between a setup and a merge). Each takes `--iterations` and
`--concurrency`. Build them with `--release`: a debug build is much slower.

## See also

- [Performance Optimization](../../../how-to/embed/performance-optimization/): pool sizes and `DefaultRunnerConfig`.
- [Computation Graph Performance](../../engine/architecture/): measured latency and throughput of graphs.
- [Configuration Reference](../../../reference/python-api/configuration/): every configuration field.
