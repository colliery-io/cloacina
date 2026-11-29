---
title: "Cron Scheduling"
description: "How a cron fire is claimed, handed off and recovered; how missed fire times, a limit on active runs, the interval of a run, and backfills work"
sidebar:
  order: 70
---

A cron daemon starts a process and forgets it. When the process fails to start,
or the host dies at the wrong moment, the fire is lost and nothing notices.
Cloacina's cron scheduling is built so that a fire is not lost between the
scheduler and the executor: each fire is recorded before it is handed off, and a
fire that was recorded but never started is found and fired again. It does not
promise that the workflow succeeds; it promises that the fire is not dropped.

## The parts

- **The scheduler** (`crates/cloacina/src/cron_trigger_scheduler.rs`) is one loop
  for cron schedules and trigger polls. It finds due schedules, claims fires,
  and hands each fire to the `WorkflowExecutor` (the runner).
- **`schedules`** holds one row per schedule: the workflow, the expression, the
  timezone, `next_run_at`, `last_run_at`, the catch-up policy, the limit on
  active runs. Cron schedules, trigger polls and backfills share the table,
  apart by `schedule_type`.
- **`schedule_executions`** holds one row per fire: the schedule, the fire time,
  when it was claimed, and the workflow execution it started. It is the audit
  record of what was scheduled and what ran.
- **The cron recovery service** (`crates/cloacina/src/cron_recovery.rs`) finds
  fires that were claimed and never started.
- **`CronEvaluator`** (`cloacina-workflow`) computes fire times.

## Registration

A workflow has one schedule per cron expression and timezone (a unique index
holds this; named instances are separate). A second registration of the same
workflow, expression and timezone returns the id of the schedule that exists and
keeps its next and last run times; it updates the catch-up policy and the limit
on active runs when the call declares them. The same holds for the schedule of a
packaged trigger each time its package is loaded, on each server replica: two
replicas that load one package at the same moment get the same row.

## How a fire is taken

When a schedule is due, the scheduler computes the fire times it wants (one, or
several for a catch-up) and claims them in one transaction:

1. An UPDATE of the schedule row that matches only when `next_run_at` still has
   the value the scheduler read, and is due, enabled and not paused. A scheduler
   that read an older row matches nothing and moves on. The UPDATE also locks the
   row until the transaction ends.
2. When the schedule has a limit on active runs, a count of its active runs. At
   the limit, nothing is taken and the schedule stays due.
3. One `schedule_executions` row per fire taken, with no workflow execution yet.
4. `last_run_at` and `next_run_at` moved to the last fire taken.

Then, for each fire, the scheduler hands the workflow to the runner and links the
`schedule_executions` row to the workflow execution it got back.

So the claim and the handoff are two steps. The record of intent is written
first; the link is written after a handoff that worked. A fire whose handoff
failed, or whose process stopped between the two steps, is a row with no
workflow execution. That gap is what recovery looks for.

The row lock and the compare on `next_run_at` are the only coordination. Several
schedulers (server replicas) can run on one database with no leader: two cannot
take the same fire, and two cannot both start a run past the limit. Adding or
removing a replica needs no change.

## Recovery

Every 5 minutes (`cron_recovery_interval`) the recovery service looks for
`schedule_executions` rows that were claimed more than 10 minutes ago
(`cron_lost_threshold_minutes`), are not complete, and are not linked to a live
workflow execution. For each one:

- A row linked to an execution that is still running is skipped: that is a
  running workflow, not a lost fire.
- A row linked to an execution that ended is marked complete. It is not fired
  again.
- A row of a schedule that was deleted or disabled is skipped.
- A row older than `cron_max_recovery_age` (24 hours) since its claim, or with
  `cron_max_recovery_attempts` (3) spent, is given up and marked complete, so it
  frees its slot.
- Otherwise the workflow is fired again, with `is_recovery`, `recovery_attempt`
  and `original_execution_id` in its context, and with the interval of the fire
  time it stands for.

The attempt count and the claim of a recovery live on the row, not in the
process. A restart does not reset the count, and of several replicas only the one
that holds the recovery claim fires a row again. The owner beats the claim while
the workflow runs, so a recovery service that died is taken over.

## Missed Execution Handling

When a scheduler starts after downtime and finds fire times that have passed, the
`catchup_policy` of the schedule decides what happens:

| Policy | Behaviour |
|---|---|
| `skip` (the default) | One run, with the fire time that was due; the other missed fire times are dropped and `next_run_at` moves to the next future fire. Right when a missed fire has no worth (a dashboard refresh). |
| `run_all` | Every missed fire time runs, oldest first. Right when each fire is its own durable work (one table build per hour). |

### After a restart, with packaged workflows

The schedule row of a packaged workflow stays in the database while the server is
down. After the restart the scheduler and the reconciler start together, and the
reconciler needs some time to load each package.

- The scheduler takes a fire only for a workflow that its runner has loaded. A
  schedule whose workflow is not loaded yet stays due. The scheduler looks at it
  again each second and when the reconciler registers a schedule, and takes the
  fire once the workflow is loaded.
- When a package is loaded, its schedule is registered again and keeps its
  `next_run_at` and `last_run_at` (see [Registration](#registration)).

So the fire times missed during the restart follow the catch-up policy. This
holds for the `public` tenant and for each tenant's runner. A schedule whose
workflow is never loaded stays due, and `cloacina_schedule_lag_seconds` grows
for it. Unloading a package removes its schedule rows.

### How `run_all` works through a backlog

No missed fire time is dropped, however long the backlog is:

- One claim takes at most `cron_max_catchup_executions` fires (100 by default).
  That is a batch size, not a cap: the claim moves `last_run_at` to the last fire
  it took and `next_run_at` to the one after, the schedule stays due while that
  is in the past, and the next pass goes on from there.
- A `run_all` schedule has one active run at a time, or as many as its
  `max_active_runs`. The scheduler does not wait for a run: at the limit it takes
  nothing and leaves the schedule due. When a run ends, the next fire is taken at
  once in the same process; another replica sees it within a second.
- A run is active while its `schedule_executions` row is open and its workflow
  execution has not reached `Completed`, `Failed` or `Cancelled`. A failed run
  does not stop the backlog.
- The backlog starts at `last_run_at`, or at the creation of a schedule that
  never ran. `run_all` does not reach before the schedule was created; a
  [backfill](#backfill) does.
- Each catch-up run gets the interval of the fire time it stands for.

While a backlog drains, `cloacina_schedule_lag_seconds` shows the age of the
oldest fire not yet taken, and falls as the backlog drains. An alert on that
gauge fires during a long catch-up.

A handoff that is lost holds a slot of the schedule until recovery fires it again
or gives it up (see [Recovery](#recovery)). Recovery measures the age from the
claim, so a catch-up fire for an old interval is recovered like any other. With
`cron_enable_recovery` off, nothing frees the slot: a lost handoff then holds a
`run_all` schedule until its row is completed by hand.

The policy is declared with the schedule; a value other than `skip` or `run_all`
is an error:

| Declared in | How |
|---|---|
| Rust packaged trigger | `#[trigger(on = "wf", cron = "0 * * * *", catchup = "run_all")]` |
| Python packaged trigger | `@cloaca.trigger(on="wf", cron="0 * * * *", catchup="run_all")` |
| Named instance (HTTP) | `"catchup_policy": "run_all"` in `POST /v1/tenants/{tenant}/workflows/{name}/instances` |
| Named instance (CLI) | `cloacinactl instance create wf name --cron "0 * * * *" --catchup run_all` |
| Embedded Rust | `runner.register_cron_workflow_with_options(wf, expr, tz, &CronScheduleOptions { catchup_policy: Some(CatchupPolicy::RunAll), max_active_runs: None })` |
| Embedded Python | `runner.register_cron_workflow(wf, expr, tz, catchup_policy="run_all")` |

A packaged trigger that declares no policy does not change the policy of a
schedule that exists, so a policy an operator set on the row survives a reload of
the package.

## A limit on active runs

A cron schedule can declare `max_active_runs`: the most runs of that schedule
active at once. When the schedule is due and has that many active runs, the
scheduler starts no new run and leaves the schedule due. It looks again when a run
of the schedule ends, and each second.

| Policy | `max_active_runs` not declared | `max_active_runs = N` |
|---|---|---|
| `skip` | No limit. A fire starts a run even while the run before it is active. | A fire that comes due at the limit waits. When a run ends the schedule fires once, for the due time it was held at; the fire times missed in between are skipped. With `N = 1` runs do not overlap. |
| `run_all` | One active run: the missed fire times run one after another, oldest first. | Up to `N` active runs: the backlog drains `N` at a time. Runs start oldest first; with `N` above 1 they can end in any order. |

It is declared next to the catch-up policy (`max_active_runs = 4` on
`#[trigger]` and `@cloaca.trigger`, `"max_active_runs": 4` for an instance over
HTTP, `--max-active-runs 4` in the CLI, `max_active_runs: Some(4)` in
`CronScheduleOptions`, `max_active_runs=4` in Python). The value is 1 or more; `0`
is an error. It is stored in `schedules.max_active_runs` (NULL when not
declared). A packaged trigger that declares no limit does not change the limit of
a schedule that exists.

The limit counts the runs that this schedule started. It does not count a manual
run of the same workflow, a run started by another schedule or trigger, or the
runs of another named instance: each schedule row has its own count. It limits
workflow runs, not tasks; `max_concurrent_tasks` still bounds the tasks.

A long backlog is cheap to hold: 5,500 missed hourly fire times are two
timestamps on the schedule row, and the scheduler starts `N` runs at a time.

## The interval of a run

Each cron run gets the interval it covers in its context, next to the other
scheduler keys:

| Key | Value |
|---|---|
| `scheduled_time` | The fire time of this run. |
| `interval_start` | The fire time of the expression before `scheduled_time`. |
| `interval_end` | Equal to `scheduled_time`. |
| `schedule_id`, `schedule_timezone`, `schedule_expression` | The schedule that fired. |

The times are RFC 3339 strings in UTC. An hourly schedule that fires at
`2026-01-01T05:00:00+00:00` gets `interval_start = 2026-01-01T04:00:00+00:00` and
`interval_end = 2026-01-01T05:00:00+00:00`. A task that builds a table from
landed files reads the two keys and takes the files of that hour.

The interval follows the cron expression in the timezone of the schedule, so it
is not always the same length: a daily schedule in `America/New_York` has one 23-hour
interval and one 25-hour interval each year. The start of one interval is always
the end of the one before. A catch-up run and a run that recovery fires again get
the interval of the fire time they stand for, not of the time they start.

### The same keys on a manual run

`interval_start` and `interval_end` are not reserved. A manual run sets them in
its context like any other key:

```bash
curl -X POST "$SERVER/v1/tenants/acme/workflows/build_hourly_table/execute" \
  -H "Authorization: Bearer $KEY" -H "Content-Type: application/json" \
  -d '{"context": {"interval_start": "2026-01-01T04:00:00+00:00", "interval_end": "2026-01-01T05:00:00+00:00"}}'
```

So a workflow reads its interval from the same keys in a scheduled run, a manual
run and a backfill.

The server checks the two keys on a manual run. A run that sets one must set
both. Each is an RFC 3339 timestamp in a string, and `interval_end` is after
`interval_start`. A run that breaks a rule gets `400` with the code
`invalid_interval` and a message that names the key. A run with neither key is
not checked.

The other scheduler keys (`scheduled_time`, `schedule_id`, `schedule_timezone`,
`schedule_expression`, `trigger_name`, `triggered_at`) stay reserved: a manual
run that sends them has them dropped, with no error. On a cron run the scheduler
writes all of its keys after the bound params of an instance, so a param named
`interval_start` does not change the interval of a scheduled run.

## Backfill

A backfill is a bounded second schedule for one workflow. It runs the workflow
once for each fire time of a cron expression from a start to an end, oldest
first, and then turns itself off. It loads the history that `run_all` does not
reach, and runs a range again.

```bash
cloacinactl backfill create build_hourly_table \
  --cron "0 * * * *" --start 2026-01-01T00:00:00Z --end 2026-08-18T23:00:00Z \
  --max-active-runs 8
```

### The range

The backfill takes each fire time `F` of the expression with
`start <= F <= end`. Each fire time is one interval, with the same meaning as on a
cron run: `interval_end = F` and `interval_start` is the fire time before `F`. A
backfill of one interval has `start = end = F`. One backfill holds at most
100,000 intervals.

Each run gets the keys of a cron run and `backfill_id`. The params of the
backfill are merged first, so the scheduler's keys win.

### How it is stored

A backfill is a row of `schedules` with `schedule_type = backfill`,
`catchup_policy = run_all`, and `max_active_runs` (1 when not given).
`last_run_at` is its position (at creation, the fire time before the range) and
`next_run_at` the next fire time to take. A `backfill` JSON column holds `start`,
`end`, `first_fire`, `last_fire`, `total`, and for a retry `fire_times` and
`retry_of`. `start_date` and `end_date` stay empty, because the scheduler
compares those with the wall clock and a backfill is bounded by fire time.

So a range of 5,500 intervals is one row, and its progress is one timestamp. The
`schedule_executions` rows of the backfill record which intervals got a run.

The type keeps the row apart from live schedules: the registration of a packaged
cron trigger matches rows of type `cron` only, the schedule list
(`GET /v1/tenants/{tenant}/triggers`) leaves backfills out, and
`cloacina_schedule_lag_seconds` reads cron schedules only.

### How it runs

On each pass the cron loop looks at the due backfills. For one backfill it
computes the next fire times of the range (at most `cron_max_catchup_executions`,
none after the present) and takes them with the same claim as a `run_all`
schedule.

- **Order.** Intervals start oldest first; with a limit above 1, runs can end in
  any order.
- **Its own limit.** The limit counts the runs of the backfill only. The live
  schedule keeps its own limit, and the two do not wait for each other.
- **Overlap.** A backfill can cover fire times that the live schedule ran or will
  run. Nothing checks for it: the workflow must be safe to run twice for one
  interval.
- **A failed run.** The backfill goes on. An interval failed when its run ended
  `Failed` or `Cancelled`, or when no run could be started for it.
- **The end.** When no fire time is left and no run is active, the scheduler
  disables the row. Cancel disables the row too; active runs end on their own.

`GET /v1/tenants/{tenant}/workflows/{name}/backfills/{id}` and
`cloacinactl backfill inspect` give the totals, the position, the status and the
failed intervals. `POST …/backfills/{id}/retry` and `cloacinactl backfill retry`
create a new backfill from the failed intervals of an earlier one. See
[Load history with a backfill](../../../how-to/service/load-history-with-a-backfill/).

## Cron expressions

`CronEvaluator` parses expressions with the [`croner`](https://crates.io/crates/croner)
crate, with optional seconds: the standard 5-field form (`minute hour day month
weekday`) and a 6-field form with a leading seconds field (`*/3 * * * * *` is
every 3 seconds). Fire times are computed in the timezone of the schedule (an
IANA name such as `America/New_York`) and stored in UTC. The schedule of a
packaged cron trigger is registered in the trigger's `timezone`, or UTC when it
names none.

## See also

- [Cron schedule](../../primitives/scheduling/cron-schedule/): the primitive.
- [Tutorial 05: Cron scheduling](../../../tutorials/embed/05-cron-scheduling/).
- [Configuration reference](../../../reference/configuration/): the `cron_*`
  settings.
- [Metrics catalog](../../../reference/metrics-catalog/).
