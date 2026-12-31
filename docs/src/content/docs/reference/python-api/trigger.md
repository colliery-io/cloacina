---
title: "Trigger Decorator"
description: "Define event-driven workflow triggers with the @trigger decorator"
sidebar:
  order: 55
---

The `@trigger` decorator defines a trigger. A poll trigger calls your function
at an interval, and fires a workflow when your condition is true. A cron
trigger fires a workflow on a cron schedule.

```python
import cloaca

@cloaca.trigger(on="file_processor", name="file_watcher", poll_interval="10s")
def file_watcher():
    new_file = check_for_new_files("/data/inbox/")
    if new_file:
        return cloaca.TriggerResult.fire(cloaca.Context({"filename": new_file}))
    return cloaca.TriggerResult.skip()
```

## Decorator parameters

All parameters are keyword-only. They are the same as the parameters of
Rust's [`#[trigger]`](../../macros/) macro.

| Parameter | Meaning |
|-----------|---------|
| `on` (str) | The name of the workflow that the trigger fires. A cron trigger **must** have it. A poll trigger can omit it, if workflows subscribe to the trigger. |
| `name` (str) | The identifier of the trigger. The default is the name of the function. |
| `poll_interval` (str) | The time between two polls (for example `"5s"`, `"100ms"` or `"1m"`). The default is `"30s"`. |
| `cron` (str) | A cron expression. The framework does not poll: it schedules the `on` workflow on this expression, and does not use the function body. |
| `timezone` (str) | The IANA timezone of the `cron` schedule (for example `"America/New_York"`). The default is UTC. A cron trigger registers its schedule in this timezone, in a package and in an embedded application. |
| `catchup` (str) | The catch-up policy of the `cron` schedule: `"skip"` or `"run_all"`. With `"run_all"`, the schedule runs each fire time that it missed while no scheduler ran, the oldest first. If you do not give it, a new schedule gets `skip`, and a schedule that exists keeps its policy. |
| `max_active_runs` (int) | The maximum number of runs of the `cron` schedule that can be active at the same time, 1 or more. At the limit, the scheduler starts no new run and keeps the schedule due. If you do not give it, a `"run_all"` schedule runs one fire time at a time, and a `"skip"` schedule has no limit. |
| `allow_concurrent` (bool) | Whether the trigger can start an execution while another execution with the same context runs. The default is `False`. See [Deduplication](#deduplication). |
| `poll_timeout` (str) | The time limit of one poll (for example `"90s"`). At the limit, the poll fails and fires nothing. The default for a function is 30 s: `trigger_poll_timeout` of an embedded runner, or `--fleet-poll-timeout-s` on an agent. The default for a provider member is 60 s. The maximum on an agent is 24 hours. Do not use it with `cron`. |

The decorator raises `ValueError` in these cases:

- You set both `cron` and `poll_interval`.
- You set `cron` without `on`.
- You set `catchup` or `max_active_runs` without `cron`.
- `catchup` is not one of the two values.
- `max_active_runs` is 0.
- `poll_interval` is not a valid duration.
- You set `poll_timeout` with `cron`, or it is 0 or not a valid duration.

In an embedded application, declare the cron trigger before you create the
`DefaultRunner`. The runner then registers one cron schedule for the `on`
workflow. A runner started again on the same database keeps that schedule
and makes no second one. A cron trigger that you declare after you create the runner
gets no schedule from that runner. If the runner cannot register the
schedule (for example, cron scheduling is off in its configuration), it logs
a warning and starts without it.

In a package, the trigger can be in the module of a workflow or in the module
of a computation graph. A trigger fires a workflow, never a graph. Thus a
trigger in a graph module names the workflow of another package in `on`. Its
schedule starts when the package loads, and stops when the package unloads.

There are two ways to put a workflow on a cron schedule:

- A cron trigger, when the schedule is part of the workflow. The declaration
  stays with the code. It is the only way in a package.
- [`register_cron_workflow`](../runner/#cron-scheduling) on a runner, when
  the program decides the schedule while it runs, for example from its
  configuration. It gives the ID of the new schedule.
  [Tutorial 05](../../../tutorials/embed/05-cron-scheduling/) uses it.

:::note[Make a cron package]
`cloacinactl package new <name> --lang python --kind cron` makes a
package with one `@cloaca.task` and one `@cloaca.trigger(on=..., cron=...)`
declaration, ready to pack. For a full example, see
`examples/features/workflows/python-cron`.
:::

## TriggerResult

The function of a poll trigger returns a `TriggerResult`. It can also return
a `bool`: `True` fires with no context, and `False` skips. Another return
value makes the poll fail. If the function raises an exception, the poll
fails and fires nothing; the trigger polls again at the next interval.

| Method | Result |
|--------|--------|
| `TriggerResult.skip()` | The condition is false. The trigger polls again at the next interval. `is_skip_result()` is `True`. |
| `TriggerResult.fire(context=None)` | The condition is true. The trigger fires the workflow, with the context if you give one. `is_fire_result()` is `True`. |
| `cursor=` (keyword of `skip` and `fire`) | The cursor for the next poll: JSON data (a dict, a list, a str, a number or a bool). `cursor=None` clears the cursor. If you do not give it, the trigger keeps its cursor. |

If the function has a parameter, it gets the cursor. This is the value that
the last poll gave in `cursor=`, or `None` if the trigger has no cursor.

```python
@cloaca.trigger(on="load_new_rows", poll_interval="30s")
def new_rows(cursor):
    last_id = (cursor or {}).get("last_id", 0)
    newest = newest_row_id()  # Your own code.
    if newest <= last_id:
        return cloaca.TriggerResult.skip()
    ctx = cloaca.Context({"from_id": last_id + 1, "to_id": newest})
    return cloaca.TriggerResult.fire(ctx, cursor={"last_id": newest})
```

The engine saves the cursor with a fire, in the transaction that creates the
run, and on a skip. If the function raises an exception, or the fire fails,
the old cursor stays. The limit is 64 KiB of JSON text; a larger cursor fails
the poll. See [Keep a Trigger Cursor](../../../how-to/workflows/keep-a-trigger-cursor/).

## Deduplication

If `allow_concurrent=False` (the default), the trigger scheduler prevents
duplicate executions:

1. The scheduler hashes the context when the function returns `TriggerResult.fire()`.
2. The scheduler records each active execution by trigger name and context hash.
3. If an execution with the same hash runs, the trigger skips.
4. When that execution ends, the scheduler marks its record complete. Then the same context can fire again.

Thus put data that identifies the item in the context: all fires with no
context look the same. The scheduler starts a fired workflow and does not
wait for it. A long run does not delay the polls of other triggers or cron
schedules.

## Typed event surface (manual fire)

A manual fire sends a **typed event** to each workflow that subscribes to the
name of the trigger. The decorator has no `params(...)` argument: the server
makes the event surface from the union of the declared params of the
subscribed workflows (`@cloaca.workflow_params(...)`). See
[Packaged Triggers](../../../tutorials/embed/14-packaged-triggers/).

## Where a poll runs

In the daemon and in embedded use, the poll function runs in the process that
loaded the package. On a server without `--single-trust`, it runs in a worker
process of an agent of the tenant. Thus a poll trigger on a server needs a
running agent, and the module-level state of the package lasts only as long
as that worker. Keep the state that must last in the cursor (see [TriggerResult](#triggerresult)). See
[Poll triggers on agents](../../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents).

To list, enable, disable and read the history of triggers, use the
[DefaultRunner](../runner/#trigger-management) methods.

## See also

- **[Context](../context/)**: the data that a trigger gives to a workflow
- **[WorkflowBuilder](../workflow-builder/)**: define the workflows that triggers fire
- **[Tutorial: Event Triggers](../../../tutorials/embed/07-event-triggers/)**: a step-by-step trigger guide
- **[Tutorial: Cron scheduling](../../../tutorials/embed/05-cron-scheduling/)**: a schedule that the program registers on the runner
