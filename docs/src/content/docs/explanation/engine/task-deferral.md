---
title: "Task Deferral"
description: "Why a waiting task should give back its concurrency slot, how TaskHandle and defer_until do it, and the limits"
sidebar:
  order: 32
---

## The problem

An executor gives each running task a concurrency slot and holds it until the
task ends. That is right for work that computes, and wrong for a task that waits:
for a callback, a file another system writes, an approval.

```text
4 slots:
Slot 1: [task A waiting for a webhook ...........]
Slot 2: [task B waiting for a file ..............]
Slot 3: [task C waiting for an approval .........]
Slot 4: [task D waiting for an API ..............]

Tasks E, F, G: blocked, no slot free
```

The four slots hold futures that only sleep between checks, while tasks that
could work wait. The waiting task cannot simply be stopped and started later: it
holds local state it needs after the wait. What it needs is to park, give back
its slot, and get a slot again when the wait is over. That is `defer_until`.

## How it works

A task asks for a `TaskHandle` by taking a second parameter named `handle` or
`task_handle`:

```rust
#[task]
pub async fn wait_for_data(
    context: &mut Context<serde_json::Value>,
    handle: &mut TaskHandle,
) -> Result<(), TaskError> {
    handle.defer_until(|| async { data_is_ready().await }, Duration::from_secs(10)).await?;
    // the slot is held again here, and local state is intact
    Ok(())
}
```

The macro sees the parameter and makes the task report `requires_handle()`, so
the executor builds a handle for it. A task without the parameter is not
affected.

`defer_until(condition, interval)`:

1. Sets the sub-status of the task to `Deferred` (when there is a DAL).
2. Gives back the semaphore permit; the slot is free for another task.
3. Sleeps for the interval, then calls the condition; repeats until it is true.
4. Takes a permit again. This waits when all slots are in use, and fails when
   the executor shuts down, so the task fails and does not hang.
5. Sets the sub-status back to `Active` and returns.

While it waits, the task is an ordinary parked Tokio future that wakes only to
check its condition. The scheduler does not track it in any special way; the only
coordination is the semaphore.

A task that resumes competes for a slot like any new task: first come, first
served, with no priority. The executor never runs more than its slot count at
once, so a resumed task can wait for a slot.

The handle reaches the task through Tokio task-local storage, because the
`Task::execute()` signature is the same for every task. The generated code takes
the handle out, passes it to the function, and puts it back; when the handle is
dropped its permit returns to the semaphore, so a panic leaks no slot.

A packaged task defers through the host: the cdylib calls `release_slot`,
`reclaim_slot` and `set_sub_status` on the `CloacinaHost` interface (see
[Packages and the FFI boundary](../packaging/)). In Python, `handle.defer_until(
condition, poll_interval_ms=...)` is a blocking call with the same behaviour; see
the [Python task reference](../../../reference/python-api/task/).

## When to defer

Defer when the wait is long next to the work: polling the status of a long request
to an external service, waiting for a file, a person, or the end of a rate-limit window. For a wait
of a few seconds, `tokio::time::sleep` is simpler and holds the slot for little
time.

Compared with splitting the work into two tasks, deferral keeps the local state:
variables from before the wait are still in scope after it. Two tasks must put
that state into the context and read it back. Compared with parking the work in
a message queue, deferral needs no broker and no serialization; the parked future
is the state. The cost is the limit below.

## Limits

- **A restart loses the wait.** The parked future lives in memory only. If the
  process stops, the task's future is gone; with claiming on, the stale claim
  sweeper later makes the task `Ready`, and it runs again from the start. When
  the wait must survive a restart, split the task and keep the condition in the
  database.
- **Memory.** A parked future keeps its locals. A buffer allocated before the
  wait is held for the whole wait. Thousands of deferred tasks add up.
- **Latency of the interval.** The condition is checked once per interval, so a
  condition that turns true just after a check is seen one interval later. A
  short interval reacts faster and wakes more often.
- **The condition.** It is called many times, must be cheap (it runs on a Tokio
  worker), and returns `bool`: handle errors inside it and return `false` to keep
  waiting.

The sub-status is visible through the task execution APIs, so a task that stays
`Deferred` longer than expected can be found and alerted on.

## See also

- [Tutorial 08: Task deferral](../../../tutorials/embed/08-task-deferral/)
- [Task execution](../dispatcher-architecture/): slots, claims and the executor.
- [Macro reference](../../../reference/macros/): the `#[task]` handle parameter.
