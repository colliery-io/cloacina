---
title: "Subscription fan-out"
description: "Why workflows that start from a reactor firing go through a database log: the firing log, the watermark of each subscription, at-least-once delivery, and how it differs from trigger-name fan-out"
sidebar:
  order: 50
---

A reactor can start workflows as well as computation graphs. This page explains
why that path goes through the database, what it guarantees, and how it differs
from trigger-name fan-out. For the steps, see
[Subscribe a workflow to a reactor](../../../how-to/embed/subscribe-workflow-to-reactor/)
and [Filter reactor firings with CEL](../../../how-to/computation-graphs/filter-reactor-firings-with-cel/).

:::caution[Two things are called fan-out]
**Reactor subscription fan-out** (this page): a reactor fires, and workflows
subscribed to the reactor's name start, through a log in the database.

**Trigger-name fan-out**: several workflows name one
[trigger](../../primitives/scheduling/trigger/), and all of them run when it
fires. No reactor, no firing log and no watermark are involved. See
[Trigger-name fan-out vs reactor subscription fan-out](#trigger-name-fan-out-vs-reactor-subscription-fan-out).
:::

## Two kinds of subscriber

A reactor does not know its subscribers. Each subscriber names the reactor it
follows.

| Subscriber | Declared with | Path |
|---|---|---|
| Computation graph | `#[computation_graph(trigger = reactor("name"))]` | In process: the reactor calls the graph |
| Workflow | `runner.subscribe_workflow_to_reactor(reactor, workflow, tenant, predicate)` (Python: `when=`) | Through the database: a firing row, read by a poll loop |

Both see the same input cache. The in-process path is fast and keeps nothing
across a restart. The database path is durable and at-least-once.

## Why workflows go through the database

A workflow execution is durable: the scheduler owns its life (it is created,
claimed, run, retried). Tying the start of an execution to an in-process firing
would join two lives that must stay apart:

- The reactor loop is a hot path. Creating an execution for each subscriber on
  each firing would slow it.
- A firing that arrives while a subscriber is down would be lost.
- A crash between "the reactor fired" and "the execution was created" would lose
  the firing.

So the reactor writes one small row per firing and goes on. A separate poll
loop reads the rows, applies any CEL predicate, and starts the executions.

## What is written and read

When a reactor fires, and it has a DAL and a tenant, it writes one row to
`reactor_firings` before it runs the graph:

| Column | Holds |
|---|---|
| `id` | The firing id |
| `reactor_name`, `tenant_id` | Who fired |
| `payload` | The input cache: a bincode map from source name to the boundary bytes |
| `fired_at` | When it fired |

The state of each subscription is a row of `reactor_trigger_subscriptions`:
`reactor_name`, `workflow_name`, `tenant_id` (unique together), `enabled`,
`predicate_expression` (the optional CEL filter), `last_seen_fired_at` (the
watermark), and the error state of the predicate. The watermark is the only
thing that separates a delivered firing from a pending one.

## The poll loop

On each pass (every second by default) the scheduler reads every enabled
subscription. For each one it reads up to 100 firings of its reactor with
`fired_at` after the watermark, oldest first, and for each firing:

1. It builds the input context: one key per source (the boundary decoded as
   JSON, or a hex string when it is not JSON), plus `reactor_name`,
   `reactor_firing_id` and `reactor_fired_at`.
2. With a predicate, it evaluates the CEL expression on `payload`, `reactor`
   and `tenant`:
   - `true`: go on.
   - `false`: do not start the workflow; move the watermark past the firing.
   - An error: do not start the workflow and do not move the watermark, so the
     firing is read again on the next pass. After 5 errors in a row on one
     firing, the firing is dead-lettered: the subscription is marked degraded,
     the error is kept on its row, and the watermark moves past the firing.
3. It starts the workflow and does not wait for it.
4. It moves the watermark to the firing's `fired_at`.

When a start fails, the loop stops for that subscription and leaves the
watermark where it is; the firing is tried again on the next pass. Other
subscriptions go on.

## At-least-once

The watermark moves after the start. A firing can therefore start a workflow
twice: when the process stops between the start and the watermark update, or
when the watermark update fails. A workflow that follows a reactor must be
idempotent per firing. The context carries `reactor_firing_id` to use as the
key.

The in-process path is at-most-once.

## Retention

The firing table grows by one row per firing. Every hour the scheduler deletes
the firings older than the retention (7 days by default). The delete does not
look at watermarks: a subscription that is more than the retention behind skips
the firings that were deleted. The retention is also how far back the question
"what did this reactor fire?" can be answered.

## The two paths together

The reactor writes the firing row first and then runs its graphs. The graphs
bound to the reactor run at the same time on the same snapshot. A workflow
subscriber starts on the next pass of the poll loop, so its delay is about half
the poll interval on average plus the time to create and claim the execution.

A consumer that needs a fast decision and a durable effect can declare both: a
graph for the decision and a workflow for the effect.

## Which one to use

| You want | Use |
|---|---|
| A workflow that runs on each reactor firing, durable across restarts | A reactor subscription (this page) |
| A computation graph that runs on each firing, with the lowest latency | `#[computation_graph(trigger = reactor("..."))]` |
| A workflow that runs from a source that is not a reactor (cron, a file, an HTTP poll) | A [trigger](../../primitives/scheduling/trigger/) |
| A fast graph and a durable workflow | Both |

## Trigger-name fan-out vs reactor subscription fan-out

| | Reactor subscription fan-out | Trigger-name fan-out |
|---|---|---|
| Publisher | A reactor | A [trigger](../../primitives/scheduling/trigger/) (poll or cron) |
| Consumers | Workflows subscribed to the reactor | Workflows that name the trigger in `#[workflow(triggers = ["..."])]` |
| Consumers found from | `reactor_trigger_subscriptions` rows | The workflow metadata in the registry |
| Transport | The `reactor_firings` log and a watermark | In process, at fire time |
| Delivery | At-least-once, durable across restarts | The primary workflow is the result; the others are best effort |
| Consumers in other packages | Yes | Yes |

A trigger is a named fan-out point. Its primary workflow is the one in `on`.
Any other workflow, in any package, subscribes by naming the trigger. When the
trigger fires (from the scheduler's poll or a manual fire), every subscribed
workflow runs.

The subscribers come from the workflow metadata of the registry, not from the
schedule table. A workflow in package B that names a trigger of package A has no
schedule row of its own, and still runs.

The primary workflow gives the audit record, the return value and the error. If
it fails, the fire fails. Each other subscriber runs on its own; its failure is
logged and fails nothing else. `Context` is not `Clone`, so the scheduler turns
the context into JSON once and builds a new `Context` for each subscriber: all
start from the same input, and none can change another's context.

A cron schedule with no trigger name binds one workflow and fans out to no one.

## See also

- [Subscribe a workflow to a reactor](../../../how-to/embed/subscribe-workflow-to-reactor/)
- [Filter reactor firings with CEL](../../../how-to/computation-graphs/filter-reactor-firings-with-cel/)
- [Trigger](../../primitives/scheduling/trigger/)
- Code: `crates/cloacina/src/cron_trigger_scheduler.rs`,
  `crates/cloacina/src/dal/unified/reactor_subscriptions.rs`.
- Example: `examples/features/computation-graphs/filtered-reactor/`.
