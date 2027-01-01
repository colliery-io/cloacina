---
title: "Cron Scheduling"
description: "How a cron fire is claimed, handed off and recovered; how missed fire times, a limit on active runs, the interval of a run, and backfills work"
sidebar:
  order: 70
---

A cron daemon starts a process and forgets it; a fire lost at the wrong moment
goes unnoticed. Cloacina records each fire before it hands it off, and finds and fires again a
fire that was recorded but never started. It does not promise that the
workflow succeeds; it promises that the fire is not dropped.

## The parts

- **The scheduler** (`crates/cloacina/src/cron_trigger_scheduler/`): one loop
  for cron schedules and trigger polls. The cron check is in `cron.rs`, the
  trigger polls in `triggers.rs`.
- **`schedules`**: one row per schedule, with `next_run_at` and `last_run_at`.
  Cron schedules, trigger polls and backfills share it, apart by
  `schedule_type`.
- **`schedule_executions`**: one row per fire, with its claim time and the
  workflow execution it started; the audit record of what ran.
- **The cron recovery service** (`crates/cloacina/src/cron_recovery.rs`).
- **`CronEvaluator`** (`cloacina-workflow`): computes fire times.

## Registration

A workflow has one schedule per cron expression and timezone (a unique index
holds this; named instances are separate). A second registration of the same
workflow, expression and timezone returns the existing schedule and keeps its
next and last run times; it updates the catch-up policy and the limit on active
runs when the call declares them. The same holds each time a package with a
cron trigger is loaded, on each server replica: two replicas that load one
package at the same moment get the same row.

## How a fire is taken

When a schedule is due, the scheduler computes the fire times it wants (one, or
several for a catch-up) and claims them in one transaction:

1. An UPDATE of the schedule row that matches only when `next_run_at` still has
   the value the scheduler read, and is due, enabled and not paused. It also
   locks the row until the transaction ends.
2. With a limit on active runs, a count of the active runs. At the limit,
   nothing is taken and the schedule stays due.
3. One `schedule_executions` row per fire taken, with no workflow execution yet.
4. `last_run_at` and `next_run_at` moved past the last fire taken.

Then, for each fire, the scheduler hands the workflow to the runner and links
the `schedule_executions` row to the workflow execution it got back. The
workflow execution has the id of the row. When the process stops between the
start and the link, recovery finds the run by that id. So each fire gets one
run. A fire whose process stopped before the start is a row with no workflow
execution. That gap is what recovery looks for.

Between the two steps, the package of the workflow can be unloaded, or a pause
of the workflow or of the schedule can come. Then the scheduler gives the fires
back: it moves the schedule back to the first of them and deletes their
`schedule_executions` rows. The schedule is then due, and the fires run after
the load or the resume. When another replica has already
taken a later fire, the schedule cannot go back. The rows then stay, and
recovery starts the runs. It does the same for a fire whose start the database
refused.

The row lock and the compare on `next_run_at` are the only coordination, so
server replicas share one database with no leader: two cannot take the same
fire or both start a run past the limit.

## Recovery

Every 5 minutes (`cron_recovery_interval`) the recovery service looks for
`schedule_executions` rows claimed more than 10 minutes ago
(`cron_lost_threshold_minutes`) that are not complete. For each one:

- A row with no link, whose workflow execution exists, gets the link. The next
  rules then apply to it.
- A row linked to an execution that still runs, or of a schedule that was
  deleted or disabled, is skipped.
- A row of a paused schedule or a paused workflow waits for the resume and uses
  up no attempt. The time of the pause counts for its age.
- A row whose workflow is not loaded waits for the next check, and its count of
  attempts goes back to zero.
- A row linked to an execution that ended is marked complete, not fired again.
- A row older than `cron_max_recovery_age` (24 hours) since its claim, or with
  `cron_max_recovery_attempts` (3) spent, is given up and marked complete, so it
  frees its slot.
- Otherwise recovery starts the run, with `is_recovery`, `recovery_attempt`
  and `original_execution_id` in its context, with the bound params of the
  schedule, and with the interval of the fire time it stands for.

A fire of a poll trigger has a `schedule_executions` row too, and its workflow
execution also has the id of the row. The row does not hold the context that
the trigger gave. So when the process stopped before the start, recovery starts
the run only for a trigger that has no cursor and gave no context. It closes
each other such row with no run and logs a warning. A trigger with a cursor
sees the same data at its next poll.

The attempt count and the claim of a recovery live on the row, not in the
process: a restart does not reset the count, and of several replicas only the
one that holds the recovery claim fires a row again. The owner beats the claim
while the workflow runs, so a recovery service that died is taken over.

## Missed Execution Handling

When a scheduler finds fire times that have passed, the `catchup_policy` of the
schedule decides:

- **`skip`** (the default): one run, with the fire time that was due; the other
  missed fire times are dropped. Right when a missed fire has no worth (a
  dashboard refresh).
- **`run_all`**: every missed fire time runs, oldest first. Right when each fire
  is its own durable work (one table build per hour).

The policy is declared with the schedule (see
[`#[trigger]`](../../../reference/macros/#trigger) and the
[CLI](../../../reference/cli/#instance)); another value is an error. A packaged
trigger that declares no policy does not change the policy of a schedule that
exists, so a policy an operator set survives a reload of the same version of
the package. A new version sets the policy it declares, or `skip`.

### After a restart, with packaged workflows

The schedule row of a packaged workflow stays in the database while the server
is down. After the restart the scheduler takes a fire only for a workflow that
its runner has loaded; until then the schedule stays due, and the scheduler
looks again each second and when the reconciler registers a schedule. The reload keeps
`next_run_at` and `last_run_at`, so the fire times missed during the restart
follow the catch-up policy, in every tenant. A schedule whose workflow is never
loaded stays due, and `cloacina_schedule_lag_seconds` grows for it. Unloading a
package removes its schedule rows.

A new version of a package is loaded in the same way: a schedule that both
versions declare stays due while no version is loaded, and the fire times missed
in that time follow the catch-up policy.

### How `run_all` works through a backlog

No missed fire time is dropped, however long the backlog is:

- One claim takes at most `cron_max_catchup_executions` fires (100 by default).
  That is a batch size, not a cap: the schedule stays due while `next_run_at` is
  in the past, and the next pass goes on.
- At its limit on active runs (one when not declared), the scheduler leaves the
  schedule due. When a run ends, the next fire is taken at once in the same
  process; another replica sees it within a second.
- A run is active while its `schedule_executions` row is open and its workflow
  execution has not reached `Completed`, `Failed` or `Cancelled`. A failed run
  does not stop the backlog.
- The backlog starts at `last_run_at`, or at the creation of a schedule that
  never ran. A [backfill](#backfill) reaches further back.

While a backlog drains, `cloacina_schedule_lag_seconds` shows the age of the
oldest fire not yet taken.

A lost handoff holds a slot until recovery fires it again or gives it up;
recovery measures the age from the claim, so an old catch-up fire is recovered
like any other. With `cron_enable_recovery` off, nothing frees the slot: a lost
handoff then holds a `run_all` schedule until its row is completed by hand. A
fire that the scheduler could not start has no run then, and holds no slot.

## A limit on active runs

A cron schedule can declare `max_active_runs` (1 or more): the most runs of that
schedule active at once. At the limit, the scheduler starts no new run and
leaves the schedule due; it looks again when a run ends, and each second.

| Policy | `max_active_runs` not declared | `max_active_runs = N` |
|---|---|---|
| `skip` | No limit. A fire starts a run even while the run before it is active. | A fire that comes due at the limit waits. When a run ends the schedule fires once, for the due time it was held at; the fire times missed in between are skipped. With `N = 1` runs do not overlap. |
| `run_all` | One active run: the missed fire times run one after another, oldest first. | Up to `N` active runs: the backlog drains `N` at a time. Runs start oldest first; with `N` above 1 they can end in any order. |

As with the policy, a packaged trigger that declares no limit does not change
an existing one. The limit counts only the runs that this schedule row
started: not a manual run, a run of another schedule or trigger, or the runs of
another named instance. It limits workflow runs, not tasks;
`max_concurrent_tasks` still bounds the tasks. A long backlog is cheap to hold:
5,500 missed hourly fire times are two timestamps on the schedule row.

## The interval of a run

Each cron run gets the interval it covers in its context, next to
`scheduled_time` (the fire time) and `schedule_id`, `schedule_timezone` and
`schedule_expression`:

- `interval_start`: the fire time of the expression before `scheduled_time`.
- `interval_end`: equal to `scheduled_time`.

The times are RFC 3339 strings in UTC. An hourly schedule that fires at
`2026-01-01T05:00:00+00:00` gets `interval_start = 2026-01-01T04:00:00+00:00`,
so a task that builds a table from landed files takes the files of that hour.

The interval follows the expression in the timezone of the schedule, so a daily
schedule in `America/New_York` has one 23-hour and one 25-hour interval each
year; the start of one interval is always the end of the one before. A catch-up run and a recovered run get the interval
of the fire time they stand for, not of the time they start.

### The same keys on a manual run

`interval_start` and `interval_end` are not reserved: a manual run sets them in
its context like any other key, so a workflow reads its interval from the same
keys in a scheduled run, a manual run and a backfill. The server checks them on
a manual run (see the [HTTP API](../../../reference/http-api/)). The other
scheduler keys stay reserved: a manual run that sends them has them dropped,
with no error. On a cron run the scheduler writes its keys after the bound
params of an instance, so a param named `interval_start` does not change the
interval of a scheduled run.

## Backfill

A backfill is a bounded second schedule for one workflow. It runs the workflow
once for each fire time `F` of a cron expression with `start <= F <= end`,
oldest first, and then turns itself off. It loads the history that `run_all`
does not reach, and runs a range again. Each fire time is one interval, as on a
cron run. Each run gets the keys of a cron run and `backfill_id`; the params of
the backfill are merged first, so the scheduler's keys win.

A backfill is a row of `schedules` with `schedule_type = backfill`,
`catchup_policy = run_all` and `max_active_runs` (1 when not given).
`last_run_at` is its position, so a range of 5,500 intervals is one row and its
progress is one timestamp. The type keeps the row apart from live schedules:
the registration of a packaged cron trigger matches rows of type `cron` only,
the schedule list leaves backfills out, and `cloacina_schedule_lag_seconds`
reads cron schedules only.

On each pass the cron loop takes the next fire times of each due backfill (at
most `cron_max_catchup_executions`, none after the present) with the same claim
as a `run_all` schedule.

- **Its own limit.** The live schedule keeps its own limit; the two do not wait
  for each other.
- **Overlap.** Nothing checks whether the live schedule ran or will run the same
  fire times: the workflow must be safe to run twice for one interval.
- **A failed run.** The backfill goes on. An interval failed when its run ended
  `Failed` or `Cancelled`, or when no run could be started for it.
- **The end.** When no fire time is left and no run is active, the scheduler
  disables the row. Cancel disables the row too; active runs end on their own.

To create, inspect or retry a backfill, see
[Load history with a backfill](../../../how-to/service/load-history-with-a-backfill/).
The expression format is on the
[Cron schedule](../../primitives/scheduling/cron-schedule/) page, and the
`cron_*` settings are in the
[configuration reference](../../../reference/configuration/).
