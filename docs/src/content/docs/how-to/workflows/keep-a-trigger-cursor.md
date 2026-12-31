---
title: "Keep a Trigger Cursor"
description: "Let a poll trigger remember where its last poll stopped, in Rust and in Python, so that it fires only on new data, also after a restart."
sidebar:
  order: 30
---

A poll trigger can keep a **cursor**: a JSON value that the trigger returns
from a poll and gets back at the next poll. Use the cursor to remember where
the last poll stopped, for example the last row ID that the trigger saw. The
engine stores the cursor in the database, so the cursor stays after a
restart.

This guide shows a trigger that fires once for each batch of new rows.

## Rust: a `#[trigger]` function

Give the function one parameter, `cursor: Option<serde_json::Value>`. The
function then returns a pair: the result of the poll and the cursor for the
next poll.

```rust
use cloacina::{trigger, Context, TriggerResult};
use cloacina_workflow::TriggerError;
use serde_json::{json, Value};

#[trigger(on = "load_new_rows", poll_interval = "30s")]
async fn new_rows(
    cursor: Option<Value>,
) -> Result<(TriggerResult, Option<Value>), TriggerError> {
    let last_id = cursor
        .as_ref()
        .and_then(|c| c["last_id"].as_i64())
        .unwrap_or(0);
    let newest = newest_row_id().await?; // Your own code.
    if newest <= last_id {
        // Skip. Give back the cursor to keep it.
        return Ok((TriggerResult::Skip, cursor));
    }
    let mut ctx = Context::new();
    ctx.insert("from_id", json!(last_id + 1))?;
    ctx.insert("to_id", json!(newest))?;
    Ok((
        TriggerResult::Fire(Some(ctx)),
        Some(json!({ "last_id": newest })),
    ))
}
```

- The first poll gets `None`.
- To keep the cursor, return the cursor that the poll got.
- To clear the cursor, return `None`.
- A function without the parameter keeps its cursor and does not change.

A type that implements the `Trigger` trait uses the method
`poll_with_cursor(cursor)` in the same way. The default method calls `poll()`
and keeps the cursor.

## Python: a `@cloaca.trigger` function

Give the function one parameter. It gets the cursor, or `None`. Give the next
cursor with the `cursor=` keyword of `TriggerResult.skip` or
`TriggerResult.fire`.

```python
import cloaca

@cloaca.trigger(on="load_new_rows", poll_interval="30s")
def new_rows(cursor):
    last_id = (cursor or {}).get("last_id", 0)
    newest = newest_row_id()  # Your own code.
    if newest <= last_id:
        return cloaca.TriggerResult.skip()  # The cursor stays.
    ctx = cloaca.Context({"from_id": last_id + 1, "to_id": newest})
    return cloaca.TriggerResult.fire(ctx, cursor={"last_id": newest})
```

- If you do not give `cursor=`, the trigger keeps its cursor.
- `cursor=None` clears the cursor.
- The cursor is JSON data: a dict, a list, a str, a number or a bool.

## A trigger from a provider

A provider trigger member reads the cursor with `self.cursor()` and sets it
with `self.set_cursor(..)`. See
[Author a Constructor Provider](../../constructors/author-a-provider/#trigger-members-the-cursor).

## When the engine saves the cursor

The engine stores the cursor on the schedule row of the trigger, in the
column `schedules.trigger_cursor`. Each scheduler and each server replica on
the database reads the same value.

| The poll | The cursor |
|---|---|
| Fires, and the run starts | Saved in the transaction that creates the run. |
| Skips | Saved. |
| Fires, but a run with the same context is active (`allow_concurrent = false`) | Saved, as for a skip. The active run has that work. |
| Fails (an error, a time limit) | The old cursor stays. |
| Fires, but the run is not created | The old cursor stays. The next poll sees the same data again. |
| Fires, but the server or the runner stops before the run starts | The old cursor stays. The next poll sees the same data again. |

- The limit is 64 KiB of JSON text. A larger cursor fails the poll. The
  trigger's `last_poll_error` gives the size and the limit.
- The engine writes the row only when the cursor changed.

Thus the engine saves a fire and its cursor together, or neither. The engine
loses no run, but the trigger can see the same data again after a failed
fire. Make the workflow safe to run again on the same rows.

## On a server

On a server, the poll runs on an agent of the tenant. The poll packet
carries the cursor to the agent, and the answer of the agent carries the
next cursor back. The server saves it by the rules above. An answer that
comes after the server stopped its wait saves no cursor.

## The time limit of a poll

A poll of a trigger function has the time limit of the scheduler. In an
embedded runner, this is `trigger_poll_timeout` (30 s). On an agent, it is
`--fleet-poll-timeout-s` (30 s). A poll of a provider member has
its own limit, 60 s by default. To change it, set `poll_timeout` on the
trigger, for example `#[trigger(from = .., constructor = .., poll_timeout =
"90s")]` or `@cloaca.trigger(from_=..., constructor=..., poll_timeout="90s")`.
At the limit, the poll fails and the cursor stays.
