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

The same request over HTTP:

```bash
curl -X POST "$SERVER/v1/tenants/acme/workflows/build_hourly_table/backfills" \
  -H "Authorization: Bearer $KEY" -H "Content-Type: application/json" \
  -d '{
    "cron": "0 * * * *",
    "start": "2026-01-01T00:00:00Z",
    "end": "2026-08-18T23:00:00Z",
    "max_active_runs": 8
  }'
```

The backfill takes each fire time `F` of the expression with
`start <= F <= end`. Each fire time is one interval: the interval ends at
`F` and starts at the fire time before `F`. The example has 5,520 intervals.
The first execution gets `interval_start = 2025-12-31T23:00:00+00:00` and
`interval_end = 2026-01-01T00:00:00+00:00`.

| Option | Meaning |
|---|---|
| `--cron` | The expression that gives the intervals. Omit it to use the cron schedule of the workflow, when the workflow has exactly one. |
| `--timezone` | IANA timezone of the expression. Default `UTC`, or the timezone of the workflow's schedule when you omit `--cron`. |
| `--start`, `--end` | The range, as RFC 3339 timestamps. The range includes both ends. |
| `--interval` | One interval: its fire time. The same as `--start` and `--end` with that value. |
| `--max-active-runs` | The maximum number of active executions of this backfill. Default 1. |
| `--param KEY=VALUE`, `--params FILE` | Parameter values for each execution. The server checks them against the declared params of the workflow. `--param` values replace the same keys of `--params`. |
| `--priority` | The workflow priority of each execution, from 0 (the highest) to 10. Each execution is held to the priority limit of the creator. Default: the priority that the workflow declares. |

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

`progress` holds:

| Field | Meaning |
|---|---|
| `total` | Intervals in the backfill. |
| `completed` | Intervals whose execution ended `Completed`. |
| `failed` | Intervals whose execution ended `Failed` or `Cancelled`, or did not start. |
| `running` | Intervals whose execution has not ended. |
| `remaining` | Intervals with no execution yet. |
| `last_interval_end` | The position: the end of the last interval that got an execution. |
| `next_interval_end` | The end of the next interval to get an execution. |

`status` is one of:

| Status | Meaning |
|---|---|
| `running` | Intervals remain, or an execution has not ended. |
| `completed` | Each interval got an execution and each execution ended. Look at `progress.failed` for the executions that failed. |
| `cancelled` | A user cancelled the backfill with intervals remaining, and no execution is active. |
| `paused` | The schedule row of the backfill is paused. No backfill route sets this. |

The server counts `completed` and `failed` from the execution history. With
`--run-history-retention-days`, the retention task deletes finished
executions after that period. These two counts then go down. `total`,
`remaining`, the position and the status do not change.

## How it runs

- The scheduler starts the intervals oldest first. With a limit above 1,
  executions can end in any order.
- The scheduler starts no more executions than `max_active_runs` permits.
  One pass takes a maximum of `cron_max_catchup_executions` intervals
  (default 100). The scheduler looks again when an execution of the backfill
  ends, and each second.
- The limit counts the executions of this backfill only. The live schedule
  of the workflow keeps its own limit and continues to fire.
  `max_concurrent_tasks` still limits the number of tasks that run at the
  same time.
- A failed execution does not stop the backfill. The backfill continues with
  the next interval.
- If the range goes past the present, the scheduler takes each fire time
  when that time comes.
- When each interval has an execution and no execution is active, the
  backfill turns itself off.
- The list of triggers and schedules
  (`GET /v1/tenants/{tenant_id}/triggers`) does not show a backfill. The
  gauge `cloacina_schedule_lag_seconds` does not count it.

## Run the failed intervals again

`inspect` lists the failed intervals, oldest first. Each has its
`execution_id` and its status: `Failed`, `Cancelled`, or `NotStarted` when
no execution started. The list holds a maximum of 1,000. Above that,
`failed_intervals_truncated` is `true`.

To run them again:

```bash
cloacinactl backfill retry build_hourly_table <BACKFILL_ID>
```

This command creates a new backfill of the intervals that are in the failed
state at the time of the call. The new backfill has the same cron
expression, timezone, params and priority. Its limit on active executions is
the limit of the first backfill, or `--max-active-runs` if you give it. Its
`retry_of` field holds the id of the first backfill. The command does not
change the first backfill. For a backfill with no failed interval, the
server returns `409`.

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
- [CLI: `backfill`](../../../reference/cli/#backfill)
