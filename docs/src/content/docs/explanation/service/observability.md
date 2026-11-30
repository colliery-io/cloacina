---
title: "Observability"
description: "Why the cloacina_* metrics look the way they do: bounded labels, gauges read from the database, the degraded state, and how metrics, logs and traces work together."
sidebar:
  order: 40
---

Cloacina has three observability surfaces: Prometheus metrics, structured
logs and OpenTelemetry traces. This page explains the choices behind them.
Each metric is in the [Metrics Catalog](../../../reference/metrics-catalog/).

## The `cloacina_` prefix

Every metric starts with `cloacina_` (`cloacina_compiler_` for the
compiler). One selector, `{__name__=~"cloacina_.*"}`, finds all of them, and
they do not collide with other services' metrics in a shared Prometheus.
The names and the label keys are part of the contract: a new metric is not a
breaking change, a renamed one is.

## Bounded labels

Every label value comes from a set the code bounds, not from free input:

- **No task ids, execution ids or other free strings.** Each would add a
  series per value, and the series count in Prometheus would grow without
  end.
- **Labels are enums** (`status`, `kind`, `outcome`, `reason`) or names an
  operator controls the number of (`graph`, `pool`).
- **Two names that tenants choose are allowed, with a cap.** `tenant` (one
  value per tenant an admin made) and `workflow` (the workflow name) are on
  the run and task counters, because an alert on a failed run must name
  both. `workflow` is capped at 100 names per tenant in each server process;
  later names count under `other`.
- **HTTP labels are `method` and the numeric `status`**, not the path.

One unbounded label can turn a counter of ten series into one of millions,
and the only fix is a rename. New metrics follow the checklist in the
catalog; code review enforces it.

## Gauges read from the database

A gauge kept with an `inc` and a `dec` around each piece of work drifts on
every path that skips the `dec`: a panic, a crash, a lost claim, an error in
cleanup. The drift is silent, and a restart hides it.

So `cloacina_active_workflows` and `cloacina_active_tasks` (label `tenant`)
are set on each scheduler pass from a count in the database
(`crates/cloacina/src/execution_planner/scheduler_loop.rs`). The value is
the database state, at most one pass old (100 ms by default). A crash or a
lost claim cannot make it drift: the next pass sets it right. The cost is
one count query per pass, on tables the scheduler reads anyway. The
compiler's `cloacina_compiler_queue_depth{state}` is set the same way.

A gauge of something that exists only in memory is counted with `inc` and
`dec`: `cloacina_ws_connections_active` counts open WebSocket connections,
with a guard that decrements on drop, so a panic in the handler still
decrements it.

## The `degraded` state of a reactor

`cloacina_component_health{graph, component, state}` is `1` on a
component's current state and `0` on the others. A reactor goes to
`degraded` after 5 failed writes of its state in a row
(`PERSIST_FAILURE_DEGRADE_THRESHOLD` in
`crates/cloacina/src/computation_graph/reactor.rs`) and back to `healthy`
on the next write that succeeds. One failure is a passing database blip and
should not page anyone; five in a row is a real fault.

```promql
cloacina_component_health{component="reactor",state="degraded"} == 1
```

The alert fires on the gauge's value, so it needs no rate window.
`cloacina_reactor_persist_failures_total{graph, reactor, kind}` shows which
write fails.

## Durations are summaries

The server and the compiler install the Prometheus recorder with no bucket
settings, so each duration metric is exported as a summary (quantiles over
the recent window), not as a histogram with buckets. A summary cannot be
added up across replicas: read its quantiles per replica.

## Metrics, logs and traces

- **Metrics** answer how many, how fast, and whether it is healthy, over
  long windows and at low cost. `/metrics` is always on. Who can read it is
  in the [Security Model](../security-model/#metrics-and-health-posture).
- **Logs** answer what happened to one request, task or firing. Each line
  carries the request id, and a line written while a task runs carries the
  tenant, workflow, execution, task and attempt. Logs are JSON when asked
  for, rotated daily, and kept for `--log-retention-days` (default 14).
  Task output is not stored: a task's prints go to the log of the process
  that ran it. See [Find a Task's Logs](../../../how-to/service/find-a-tasks-logs/).
  The scheduler checks each active run about ten times a second. A problem
  of one run that it finds on each check is logged when it starts or
  changes, then at most once a minute with the count of checks since: a
  run whose task readiness update fails (`ERROR`), and
  a run with a task whose dependency task has no row in the run (`WARN`
  "Dependency task … not found").
- **Traces** answer where the time went across components. The OpenTelemetry
  layer is on only when `OTEL_EXPORTER_OTLP_ENDPOINT` is set.

Start from a metric that fires, narrow it by its labels, then go to the logs
of the request or task, and to traces when the slow part is not clear.

## What Cloacina does not ship

- **Alert rules.** The thresholds depend on your service levels: a graph
  firing at 100 ms at p99 is fine for batch work and too slow for others.
  The metrics are the same everywhere; the alerts cannot be.
- **A gauge of pending executions.** For the backlog of tasks, alert on
  `cloacina_oldest_waiting_task_age_seconds` (tasks that are ready and wait
  for a slot) and on `cloacina_schedule_lag_seconds` (how late the most
  overdue cron schedule is).

## See also

- [Metrics Catalog](../../../reference/metrics-catalog/)
- [Performance Tuning](../../../how-to/service/performance-tuning/)
- [Observe Execution State](../../../how-to/embed/observe-execution-state/)
