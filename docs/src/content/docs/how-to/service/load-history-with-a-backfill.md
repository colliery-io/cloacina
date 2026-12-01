---
title: "Load History with a Backfill"
description: "Run a workflow once for each interval of a past range, with its own limit on active runs, and run the failed intervals again."
sidebar:
  order: 84
---

A backfill starts one execution of a workflow for each interval of a range,
oldest first. Use it to load history: the intervals from before the workflow
had a schedule, or a range that you must build again.

A backfill is a second schedule for the workflow, with a start and an end.
It has its own limit on active executions, separate from the live schedule.
It turns itself off after its last interval.

## Before you start

- The workflow reads its interval from the context keys `interval_start`
  and `interval_end` (see [the interval of a run](../../../explanation/engine/cron-scheduling/#the-interval-of-a-run)).
- The execution of an interval is safe to repeat. A backfill can cover fire
  times that the live schedule ran or will run. Nothing checks for overlap.
- The API key has the `write` role in the tenant. `list` and `inspect` need
  `read`.

## Create the backfill

Give the workflow, the cron expression that sets the intervals, and the
range:

```bash
cloacinactl backfill create build_hourly_table \
  --cron "0 * * * *" \
  --start 2026-01-01T00:00:00Z \
  --end 2026-08-18T23:00:00Z \
  --max-active-runs 8
```

The HTTP form is `POST /v1/tenants/{tenant_id}/workflows/{name}/backfills`.

The backfill takes each fire time `F` of the expression with
`start <= F <= end`. Each fire time is one interval: the interval ends at
`F` and starts at the fire time before `F`. The example has 5,520 intervals.
The first execution gets `interval_start = 2025-12-31T23:00:00+00:00` and
`interval_end = 2026-01-01T00:00:00+00:00`.

Without `--cron`, the backfill uses the cron schedule of the workflow, when
the workflow has exactly one. `--interval <fire time>` makes a backfill of
one interval. `--max-active-runs` defaults to 1. The command also takes
`--timezone`, `--param`, `--params` and `--priority`: see
[the cloacinactl flags](../../../reference/cloacinactl-flags/#cloacinactl-backfill-create).

One backfill holds a maximum of 100,000 intervals. Split a larger range.

The response is the backfill with its `id`. Each execution has that id in
its context as `backfill_id`.

## What each execution gets

Each execution of a backfill has these context keys, next to its params:

| Key | Value |
|---|---|
| `interval_start` | The fire time before `interval_end`. |
| `interval_end` | The fire time of the interval. |
| `scheduled_time` | Equal to `interval_end`. |
| `backfill_id` | The id of the backfill. |
| `schedule_id` | The id of the backfill. |
| `schedule_expression`, `schedule_timezone` | The cron expression and timezone of the backfill. |

The times are RFC 3339 strings in UTC.

## Watch the progress

```bash
cloacinactl backfill inspect build_hourly_table <BACKFILL_ID>
cloacinactl backfill list build_hourly_table
```

`list` shows the backfills of the workflow, newest first. It takes `--limit`
(default 100) and `--offset` (default 0).

`progress` has the counts `total`, `completed`, `failed` (ended `Failed` or
`Cancelled`, or did not start), `running` and `remaining`, and the position
`last_interval_end` and `next_interval_end`. `status` is `running`,
`completed` (each interval got an execution and each ended: look at
`progress.failed`), `cancelled` or `paused`.

The server counts `completed` and `failed` from the execution history. When
run-history retention deletes finished executions, these two counts go down.

## How it runs

- The scheduler starts the intervals oldest first, and no more than
  `max_active_runs` at a time. The limit counts the executions of this
  backfill only. The live schedule keeps its own limit and continues to fire.
- A failed execution does not stop the backfill.
- If the range goes past the present, the scheduler takes each fire time
  when that time comes.
- The list of triggers and schedules does not show a backfill, and
  `cloacina_schedule_lag_seconds` does not count it.

## Run the failed intervals again

`inspect` lists the failed intervals, oldest first. Each has its
`execution_id` and its status: `Failed`, `Cancelled`, or `NotStarted` when
no execution started. The list holds a maximum of 1,000. Above that,
`failed_intervals_truncated` is `true`.

To run them again:

```bash
cloacinactl backfill retry build_hourly_table <BACKFILL_ID>
```

This command creates a new backfill of the failed intervals, with the same
cron expression, timezone, params, priority and limit (or
`--max-active-runs`). Its `retry_of` field holds the id of the first
backfill. For a backfill with no failed interval, the server returns `409`.

To run one interval again, create a backfill of that interval:

```bash
cloacinactl backfill create build_hourly_table \
  --cron "0 * * * *" --interval 2026-03-04T07:00:00Z
```

## Cancel a backfill

```bash
cloacinactl backfill cancel build_hourly_table <BACKFILL_ID>
```

No new interval gets an execution. The active executions continue until
they end. You cannot start a cancelled backfill again. Create a new backfill
for the range that remains, from `progress.next_interval_end` to the end.

## See also

- [Cron scheduling: backfill](../../../explanation/engine/cron-scheduling/#backfill)
- [HTTP API: backfills](../../../reference/http-api/#backfills)
- [CLI: `backfill`](../../../reference/cloacinactl-flags/#cloacinactl-backfill)
