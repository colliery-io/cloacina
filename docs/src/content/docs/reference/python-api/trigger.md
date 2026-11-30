---
title: "Trigger Decorator"
description: "Define event-driven workflow triggers with the @trigger decorator"
sidebar:
  order: 55
---

The `@trigger` decorator defines a trigger. A poll trigger calls your function
at an interval, and fires a workflow when your condition is true. A cron
trigger fires a workflow on a cron schedule.

## Basic Usage

```python
import cloaca

@cloaca.trigger(
    on="my_workflow",
    poll_interval="5s"
)
def my_trigger():
    """Example trigger that checks a condition."""
    if some_condition_is_met():
        return cloaca.TriggerResult.fire()
    return cloaca.TriggerResult.skip()
```

## Decorator Parameters

All parameters are keyword-only
(`crates/cloacina-python/src/trigger.rs`). They are the same as the
parameters of Rust's `#[trigger]` macro.

- `on` (str): The name of the workflow that the trigger fires. A cron trigger **must** have it. A poll trigger can omit it, if workflows subscribe to the trigger.
- `name` (str): The identifier of the trigger. The default is the name of the function.
- `poll_interval` (str): The time between two polls of the condition (for example, `"5s"`, `"100ms"` or `"1m"`). The default is `"30s"`. You cannot set it together with `cron`.
- `cron` (str): A cron expression. The framework does not poll: it schedules the `on` workflow on this expression, and it does not use the function body. You cannot set it together with `poll_interval`.
- `timezone` (str): The IANA timezone of the `cron` schedule (for example, `"America/New_York"`). The default is UTC. A cron trigger registers its schedule in this timezone, in a package and in an embedded application.
- `catchup` (str): The catch-up policy of the `cron` schedule: `"skip"` or `"run_all"`. With `"run_all"`, the schedule runs each fire time that it missed while no scheduler ran, the oldest first. If you do not give it, a new schedule gets `skip`, and a schedule that exists keeps its policy.
- `max_active_runs` (int): The maximum number of runs of the `cron` schedule that can be active at the same time, 1 or more. At the limit, the scheduler starts no new run and keeps the schedule due. If you do not give it, a `"run_all"` schedule runs one fire time at a time, and a `"skip"` schedule has no limit.
- `allow_concurrent` (bool): Whether the trigger can start an execution while another execution with the same context runs. The default is `False`.

The decorator raises `ValueError` in these cases:

- You set both `cron` and `poll_interval`.
- You set `cron` without `on`.
- You set `catchup` or `max_active_runs` without `cron`.
- `catchup` is not one of the two values.
- `max_active_runs` is 0.
- `poll_interval` is not a valid duration.

```python
@cloaca.trigger(
    on="build_hourly_table",
    cron="0 * * * *",
    catchup="run_all",
    max_active_runs=4,
)
def hourly_table():
    pass
```

In an embedded application, declare the cron trigger before you create the
`DefaultRunner`. The runner then registers one cron schedule for the `on`
workflow. A runner started again on the same database keeps that schedule
and makes no second one. A cron trigger declared after the runner is created
gets no schedule from that runner. If the runner cannot register the
schedule (for example, cron scheduling is off in its configuration), it logs
a warning and starts without it.

:::note[Make a cron package]
`cloacinactl package new <name> --language python --kind cron` makes a
package with this shape, ready to pack. It has one `@cloaca.task` and one
`@cloaca.trigger(on=..., cron=...)` declaration
(`crates/cloacinactl/src/nouns/package/new.rs`). For a full example, see
`examples/features/workflows/python-cron`.
:::

## TriggerResult Class

The function of a poll trigger returns a `TriggerResult`. It can also return
a `bool`: `True` fires with no context, and `False` skips. Another return
value makes the poll fail.

### TriggerResult.skip()

Returns a skip result: the condition is false. The trigger polls again at the
next interval.

```python
result = cloaca.TriggerResult.skip()
assert result.is_skip_result() == True
```

### TriggerResult.fire(context=None)

Returns a fire result: the condition is true. The trigger fires the workflow.

```python
# Fire without a context
result = cloaca.TriggerResult.fire()
assert result.is_fire_result() == True

# Fire with a context
ctx = cloaca.Context({"key": "value"})
result = cloaca.TriggerResult.fire(ctx)
```

## Example with Context

Give data from the trigger to the workflow in the context:

```python
@cloaca.trigger(
    on="file_processor",
    name="file_watcher",
    poll_interval="10s",
    allow_concurrent=False
)
def file_watcher():
    """Look for new files and start the processing."""
    new_file = check_for_new_files("/data/inbox/")
    if new_file:
        ctx = cloaca.Context({
            "filename": new_file,
            "detected_at": datetime.now().isoformat()
        })
        return cloaca.TriggerResult.fire(ctx)
    return cloaca.TriggerResult.skip()
```

## Typed event surface (manual fire)

You can fire a trigger manually. A manual fire sends a **typed event** to
each workflow that subscribes to the name of the trigger. The Python
`@cloaca.trigger` decorator has no `params(...)` argument.

The server makes the event surface of
the trigger from the subscribed workflows. The surface is the **union of the
declared params of all subscribed workflows**. A workflow declares its params
with `@cloaca.workflow_params(...)` or `#[workflow(params(...))]`.

The server shows and enforces this surface. The decorator does not:

- `GET /v1/tenants/{tenant}/triggers/{name}/interface` returns the typed
  slots, the union of the declared params of the subscribers. The web UI
  makes a typed fire form from it.
- `POST /v1/tenants/{tenant}/triggers/{name}/fire` checks the event body
  against that surface. Then it starts **each** subscribed workflow, with the
  event merged into the context. For the trigger authoring flow, see
  [Packaged Triggers](../../../tutorials/embed/14-packaged-triggers/).

Thus, to give types to the manual-fire event of a trigger, declare params on
the workflows that it fires. The trigger gets their union.

## Deduplication

If `allow_concurrent=False` (the default), the trigger scheduler prevents
duplicate executions:

1. The scheduler hashes the context when the function returns `TriggerResult.fire()`.
2. The scheduler records each active execution by trigger name and context hash.
3. If an execution with the same hash runs, the trigger skips.
4. When that execution ends, the scheduler marks its record complete. Then the same context can fire again.

The scheduler starts a fired workflow and does not wait for it. A long run
does not delay the polls of other triggers or cron schedules.

```python
@cloaca.trigger(
    on="order_processor",
    allow_concurrent=False  # The default: no duplicate processing
)
def order_trigger():
    """Process each order one time."""
    order = get_pending_order()
    if order:
        ctx = cloaca.Context({"order_id": order.id})
        return cloaca.TriggerResult.fire(ctx)
    return cloaca.TriggerResult.skip()
```

## Concurrent Execution

Set `allow_concurrent=True` for a trigger that can start many executions at
the same time:

```python
@cloaca.trigger(
    on="queue_worker",
    poll_interval="1s",
    allow_concurrent=True  # Process queue items in parallel
)
def queue_trigger():
    """Process queue items in parallel."""
    item = peek_queue_item()
    if item:
        ctx = cloaca.Context({"item_id": item.id})
        return cloaca.TriggerResult.fire(ctx)
    return cloaca.TriggerResult.skip()
```

## Common Patterns

### Health Check Trigger

Fire a recovery workflow after three failures in sequence:

```python
failure_count = 0

@cloaca.trigger(
    on="service_recovery",
    poll_interval="30s"
)
def health_check():
    """Check the service health and start the recovery."""
    global failure_count

    if check_service_healthy():
        failure_count = 0
        return cloaca.TriggerResult.skip()

    failure_count += 1
    if failure_count >= 3:
        failure_count = 0
        ctx = cloaca.Context({
            "service": "api",
            "consecutive_failures": 3
        })
        return cloaca.TriggerResult.fire(ctx)
    return cloaca.TriggerResult.skip()
```

### Threshold Trigger

Fire when a metric is more than a threshold:

```python
@cloaca.trigger(
    on="scale_up",
    poll_interval="10s",
    allow_concurrent=True
)
def queue_depth_trigger():
    """Add workers when the queue is deep."""
    depth = get_queue_depth()
    if depth > 100:
        ctx = cloaca.Context({
            "queue_depth": depth,
            "action": "scale_up"
        })
        return cloaca.TriggerResult.fire(ctx)
    return cloaca.TriggerResult.skip()
```

## Where a Poll Runs

In the daemon and in embedded use, the poll function runs in the process that
loaded the package. On a server without `--single-trust`, it runs on an agent
of the tenant of the package. The server sends each poll to an agent. A
worker process of the agent imports the package and calls the function. The
answer comes back as fire (with the context) or as skip. Thus, on a server:

- A poll trigger needs a running agent of its tenant. The fleet keeps one
  agent for a tenant with a poll trigger.
- Each poll is one dispatch to an agent.
- A poll has the memory share of a task with no request. The agent stops the
  poll at `--fleet-poll-timeout-s` (a server flag, default 30).
- The module-level state of the package is in the worker of the poll. A warm
  worker keeps it between polls, if the time between two polls is not more
  than the agent flag `--warm-worker-idle-seconds` (default 60). Workers and
  agents do not share it.
- A poll can get no answer: no agent, no answer in `--fleet-poll-timeout-s`
  plus 10 seconds, a refusal of the agent, or an exception. Then the poll
  fires nothing, and `last_poll_error` of the trigger gives the reason.

See [Poll triggers on agents](../../../explanation/service/execution-agent-fleet/#poll-triggers-on-agents).

## Best Practices

### Keep Polls Fast

The poll function must be fast. Do not do heavy work in it:

```python
# Good: a fast check
@cloaca.trigger(on="processor", poll_interval="5s")
def good_trigger():
    if file_exists("/inbox/trigger.flag"):
        return cloaca.TriggerResult.fire()
    return cloaca.TriggerResult.skip()

# Bad: heavy work in the poll
@cloaca.trigger(on="processor", poll_interval="5s")
def bad_trigger():
    data = download_large_file()  # Do not do this!
    process_data(data)
    return cloaca.TriggerResult.fire()
```

### Use the Context for Deduplication

Put identifying data in the context. Then deduplication can work:

```python
# Good: the context identifies the item
ctx = cloaca.Context({
    "filename": filename,
    "file_hash": compute_hash(filename)
})
return cloaca.TriggerResult.fire(ctx)

# Bad: no identifying data
return cloaca.TriggerResult.fire()  # All fires look the same!
```

### Catch Errors

If the function raises an exception, the poll fails and fires nothing. The
trigger polls again at the next interval. To control what happens, catch the
error in the function:

```python
@cloaca.trigger(on="data_sync", poll_interval="1m")
def resilient_trigger():
    """Trigger with error handling."""
    try:
        if check_for_updates():
            return cloaca.TriggerResult.fire()
    except Exception as e:
        logging.warning(f"Trigger check failed: {e}")
    return cloaca.TriggerResult.skip()
```

## Managing Triggers

Read and control the triggers from code:

```python
runner = cloaca.DefaultRunner("sqlite://workflows.db")

# List all triggers
schedules = runner.list_trigger_schedules()
for schedule in schedules:
    print(f"{schedule['trigger_name']}: {schedule['enabled']}")

# Enable or disable a trigger
runner.set_trigger_enabled("file_watcher", False)

# Read the execution history
history = runner.get_trigger_execution_history("file_watcher")
for execution in history:
    print(f"Started: {execution['started_at']}")
```

## See Also

- **[Context](../context/)**: the data that a trigger gives to a workflow
- **[WorkflowBuilder](../workflow-builder/)**: define the workflows that triggers fire
- **[DefaultRunner](../runner/)**: run workflows and manage triggers
- **[Tutorial: Event Triggers](../../../tutorials/embed/07-event-triggers/)**: a step-by-step trigger guide
