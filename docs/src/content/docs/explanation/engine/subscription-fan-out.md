---
title: "Subscription fan-out"
description: "Why workflows that start from a reactor firing go through a database log: the firing log, the watermark of each subscription, at-least-once delivery and retention"
sidebar:
  order: 50
---

A reactor can start workflows as well as computation graphs. This page explains
why that path goes through the database and what it guarantees. For the steps,
the table columns and the poll loop, see
[Subscribe a workflow to a reactor](../../../how-to/embed/subscribe-workflow-to-reactor/),
[Triggering workflows from reactor firings](../../../how-to/embed/subscribe-workflow-to-reactor/)
and [Filter reactor firings with CEL](../../../how-to/embed/subscribe-workflow-to-reactor/).

This is not trigger-name fan-out, where several workflows name one
[trigger](../../primitives/scheduling/trigger/#fan-out) and run when it fires,
with no log and no watermark.

## Two kinds of subscriber

A reactor does not know its subscribers. Each subscriber names the reactor it
follows.

- A **computation graph** (`#[computation_graph(trigger = reactor("name"))]`)
  runs in process: the reactor calls it.
- A **workflow** (`runner.subscribe_workflow_to_reactor(...)`) runs through the
  database: the reactor writes a firing row, and a poll loop reads it.

Both see the same input cache. The in-process path is fast, at-most-once, and
keeps nothing across a restart. The database path is durable and
at-least-once.

## Why workflows go through the database

A workflow execution is durable: the scheduler owns its life (it is created,
claimed, run, retried). Tying the start of an execution to an in-process firing
would join two lives that must stay apart:

- The reactor loop is a hot path. Creating an execution for each subscriber on
  each firing would slow it.
- A firing that arrives while a subscriber is down would be lost.
- A crash between "the reactor fired" and "the execution was created" would lose
  the firing.

So the reactor writes one small row per firing to `reactor_firings` and goes
on. A separate poll loop reads the rows, applies any CEL predicate, and starts
the executions. Each subscription keeps a watermark, `last_seen_fired_at`: it
is the only thing that separates a delivered firing from a pending one. A
start that fails leaves the watermark in place, so the firing is tried again,
and other subscriptions go on.

## At-least-once

The watermark moves after the start. A firing can therefore start a workflow
twice: when the process stops between the start and the watermark update, or
when the watermark update fails. A workflow that follows a reactor must be
idempotent per firing. The context carries `reactor_firing_id` to use as the
key.

## Retention

The firing table grows by one row per firing. Every hour the scheduler deletes
the firings older than the retention (7 days by default). The delete does not
look at watermarks: a subscription that is more than the retention behind skips
the firings that were deleted. The retention is also how far back the question
"what did this reactor fire?" can be answered.

## The two paths together

The reactor writes the firing row first and then runs its graphs on the same
snapshot. A workflow subscriber starts on the next pass of the poll loop, so
its delay is about half the poll interval on average plus the time to create
and claim the execution.

| You want | Use |
|---|---|
| A workflow that runs on each reactor firing, durable across restarts | A reactor subscription |
| A computation graph that runs on each firing, with the lowest latency | `#[computation_graph(trigger = reactor("..."))]` |
| A workflow that runs from a source that is not a reactor (cron, a file, an HTTP poll) | A [trigger](../../primitives/scheduling/trigger/) |
| A fast decision and a durable effect | Both: a graph and a workflow |

## See also

- Code: `crates/cloacina/src/cron_trigger_scheduler/reactor_subscriptions.rs`,
  `crates/cloacina-storage/src/dal/unified/reactor_subscriptions.rs`.
- Example: `examples/features/computation-graphs/filtered-reactor/`.
