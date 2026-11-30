---
title: "Subscribe a workflow to a reactor"
description: "Start a workflow on each firing of a reactor through a subscription in the database. Durable, at-least-once, with an optional CEL filter."
sidebar:
  order: 18
---

This recipe starts a **workflow** each time a named **reactor** fires. The connection is a subscription that the runner keeps in the database. The subscription stays after a restart. The runner delivers each firing at least once. A CEL (Common Expression Language) predicate can filter the firings.

Use a subscription when a reactor already correlates the upstream events, and the workflow must run when the reactor fires. Use it also when durability is important.

## Background

A **reactor** publishes firings. It does not know its subscribers. Each subscriber names the reactor that it uses. More than one subscriber can use one reactor:

| Path | Mechanism | Use when |
|---|---|---|
| **In-process path** | `#[computation_graph(trigger = reactor("name"))]` | The subscriber is a computation graph, and you want the lowest latency. |
| **Subscription in the database** (this recipe) | `runner.subscribe_workflow_to_reactor(...)` | The subscriber is a workflow, and you want durability. |

The in-process path runs the graph inside the loop of the reactor. For the database path, the reactor writes one row to `reactor_firings` for each firing. A poll loop of the runner reads these rows and starts the subscribed workflows.

A reactor writes rows to `reactor_firings` only if it has a database and a tenant:

- A reactor that `cloacina-server` hosts has both.
- A reactor in a `ComputationGraphScheduler` that you give to `runner.set_graph_scheduler(...)` has both. The runner gives the scheduler its database and its tenant (`public` by default). A reactor with no tenant writes its firings under the tenant of the runner. Call `set_graph_scheduler` before you load the reactors.
- A graph that you start with `EmbeddedGraph::spawn` has no database, and its reactor writes no rows.

When the runner gives the scheduler its database, the reactors and accumulators of the scheduler also keep their state in that database. A scheduler that you made with `ComputationGraphScheduler::with_dal` keeps its own database.

[Subscription fan-out](../../../explanation/engine/subscription-fan-out/) gives the design: why the database, what at-least-once means, and how the two paths work together.

## Prerequisites

- The name of a reactor, from a `#[reactor(...)]` declaration.
- A workflow to start on the firings of the reactor.
- A `DefaultRunner` on the database that receives the firings of the reactor. In embedded use, the reactor runs in the `ComputationGraphScheduler` that you gave to `runner.set_graph_scheduler(...)`.

`subscribe_workflow_to_reactor` does not check that the reactor or the workflow exists. If the name is wrong, the subscription never fires.

## Steps

### 1. Declare the workflow

```rust
use cloacina::{task, workflow, Context, TaskError};

#[workflow(name = "price_signal_processing")]
pub mod price_signal_processing {
    use super::*;

    #[task]
    pub async fn process_signal(ctx: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        // Each source of the firing is a top-level context key.
        let quote = ctx.get("quote").cloned();
        let reactor = ctx.get("reactor_name").cloned();
        // ... do work ...
        Ok(())
    }
}
```

The runner gives the workflow a context with these keys:

| Key | Value |
|---|---|
| one key for each source | The boundary of that source in the firing. If the bytes are JSON, the value is the JSON value. If not, the value is a hex string. |
| `reactor_name` | The name of the reactor. |
| `reactor_firing_id` | The ID of the firing. |
| `reactor_fired_at` | The time of the firing, in RFC 3339 format. |

### 2. Subscribe the workflow

Call `subscribe_workflow_to_reactor` on the runner:

```rust
runner.subscribe_workflow_to_reactor(
    "pricing_reactor",           // reactor name
    "price_signal_processing",   // workflow name
    None,                        // tenant (None = "public")
    None,                        // CEL predicate (None = fire every time)
).await?;
```

In Python, use the same method. The predicate is the keyword argument `when`:

```python
runner.subscribe_workflow_to_reactor("pricing_reactor", "price_signal_processing")
```

The call is idempotent. A second call with the same reactor, workflow and tenant updates the subscription. The predicate of the later call replaces the earlier predicate.

To remove a subscription, call `unsubscribe_workflow_from_reactor(reactor, workflow, tenant)`. It returns `true` if it deleted a subscription.

#### In a package

A packaged workflow can declare its subscriptions. This is the way to subscribe a workflow on `cloacina-server`, which has no route for it. List the reactor in the `triggers` of the workflow:

```rust
#[workflow(
    name = "price_signal_processing",
    triggers = [reactor("pricing_reactor", when = "payload.quote.price > 100")],
)]
pub mod price_signal_processing {
    // ...
}
```

`when` is optional. Without it, each firing starts the workflow. The `triggers` list can also name triggers, as strings: `triggers = ["nightly", reactor("pricing_reactor")]`.

In a Python package, call `cloaca.workflow` at the top level of the entry module. Give the name of the reactor to `cloaca.reactor` as its one positional argument:

```python
import cloaca

@cloaca.task(id="process_signal")
def process_signal(context):
    return context

cloaca.workflow(triggers=[
    cloaca.reactor("pricing_reactor", when="payload.quote.price > 100"),
])
```

With a positional name, `cloaca.reactor` gives a subscription. With keyword arguments only, `@cloaca.reactor(name=..., accumulators=[...])` declares a reactor, as before. The `triggers` list of `cloaca.workflow` takes subscriptions only: a Python trigger names its workflow with `@cloaca.trigger(on=...)`. A reactor that the module lists twice fails the load. A module that declares subscriptions and has no `@cloaca.task` fails the load.

The registry reconciler of the server (or of `cloacinactl daemon`) writes the subscriptions when it loads the package, in the tenant of the package:

- At each load it makes the subscriptions of the workflow the declared set, in one transaction. It checks each `when` as `subscribe_workflow_to_reactor` does. A condition that is not valid fails the load, and the error names the workflow and the reactor.
- A new subscription starts at the load: firings from before the load do not start the workflow. A subscription that a new version of the package declares again keeps its watermark.
- When you remove the package, the reconciler deletes its subscriptions. A new version of the package that the same pass loads keeps them.
- The `source` of the row is `package`. A subscription made with `subscribe_workflow_to_reactor` has the `source` `api`. The reconciler never changes or deletes an `api` row, and an `api` call on a `package` row makes it an `api` row.

A declaration has an effect only when a reconciler loads the workflow from a package. In embedded use, call `subscribe_workflow_to_reactor`.

### 3. (Optional) Add a CEL predicate

To start the workflow only for some firings, give a CEL predicate:

```rust
runner.subscribe_workflow_to_reactor(
    "pricing_reactor",
    "price_signal_processing",
    None,
    Some("payload.quote.price > 100"),
).await?;
```

```python
runner.subscribe_workflow_to_reactor(
    "pricing_reactor", "price_signal_processing",
    when="payload.quote.price > 100",
)
```

The predicate can use these variables:

- `payload`: a map with one key for each source of the firing.
- `reactor`: the name of the reactor, as a string.
- `tenant`: the tenant of the subscription, as a string.

The runner **validates the predicate when you subscribe**. If the CEL is not valid, or it uses a different variable (for example `tennant`), the call returns an error. The runner writes nothing to the database.

The runner does not start the workflow if the predicate fails. This is fail-closed. But the runner does not discard the firing:

- If the predicate returns `false`, the runner skips the firing and moves the watermark forward.
- If the predicate **fails**, the runner **holds** the watermark and tries the firing again at the next poll. Each failure increments `cloacina_reactor_predicate_errors_total{reactor}`. The runner logs a warning with the subscription ID, the firing ID and the expression.
- After 5 failures in sequence on the same firing, the runner **dead-letters** the firing. It marks the subscription as degraded and increments `cloacina_reactor_predicate_dead_letters_total{reactor}`. Then it moves the watermark forward, so one bad firing cannot stop the subscription.

A degraded subscription has `predicate_degraded` set. `last_predicate_error`, `last_predicate_error_at` and `predicate_error_firing_id` record the dropped firing. The next successful evaluation clears the degraded marker. The `last_predicate_error*` fields stay as history.

These fields are on the `reactor_trigger_subscriptions` row. `list_reactor_subscriptions` returns them. The example `examples/features/computation-graphs/filtered-reactor` shows a complete filtered subscription.

### 4. Make sure that the subscription exists

```rust
let subs = runner.list_reactor_subscriptions(None).await?;
```

The list has one entry for each subscription of the tenant. `last_seen_fired_at` is the watermark. It moves forward when the runner processes a firing.

### 5. Test the path from end to end

Make the reactor fire. Send a boundary event to its accumulator. In embedded use, you can also send `ManualCommand::ForceFire` to the reactor through the `EndpointRegistry` of the scheduler. On `cloacina-server`, fire the reactor by hand:

- `POST /v1/health/reactors/{name}/fire`
- Or send `{"command":"force_fire"}` on the WebSocket `/v1/ws/reactor/{name}`

Then look at the executions of the workflow. Each firing starts one execution. With a CEL predicate, only the firings that pass the predicate start an execution.

## Fixed values

The runner uses these values for the subscription poll loop:

| Value | Setting | Notes |
|---|---|---|
| Poll interval | `trigger_base_poll_interval` of `DefaultRunnerConfig`, default 1 s | A shorter interval gives a lower latency and more load on the database. |
| Batch limit | 100 | The maximum number of firings for each subscription in one poll. You cannot change it on `DefaultRunnerConfig`. |
| Prune interval | 1 hour | The interval at which the runner deletes old `reactor_firings` rows. You cannot change it on `DefaultRunnerConfig`. |
| Retention | 7 days | The runner deletes `reactor_firings` rows that are older than this. You cannot change it on `DefaultRunnerConfig`. |

The [Configuration Reference](../../../reference/configuration/) gives all the settings of the runner.

## Metrics

Two counters show the subscription throughput. The [Metrics Catalog](../../../reference/metrics-catalog/) gives all the metrics.

- `cloacina_reactor_firings_total{graph, reactor}`: the firings that a reactor writes to the database.
- `cloacina_reactor_firings_pruned_total`: the firings that the prune loop deletes.

Each execution of the workflow also increments `cloacina_workflows_total{status, reason, workflow, tenant}`.

## When to use this or the Trigger trait

| You want | Use |
|---|---|
| A workflow that starts on a reactor firing, durable after a restart | This recipe (`subscribe_workflow_to_reactor`) |
| A computation graph that starts on a reactor firing, in the process, with the lowest latency | `#[computation_graph(trigger = reactor("name"))]` (see [Tutorial 10](../../../tutorials/embed/10-computation-graph/)) |
| A workflow that starts on a custom poll, event or file watch | Implement the [Trigger trait](../../../tutorials/embed/07-event-triggers/). This uses no reactor. |

## What this how-to does not cover

- **How to write a reactor.** This recipe uses a reactor that exists. [Tutorial 10 — Your First Computation Graph](../../../tutorials/embed/10-computation-graph/) shows the reactor side.
- **Replay of old firings.** The runner reads only the firings after the watermark. Cloacina has no replay function.

## See also

- [Subscription fan-out](../../../explanation/engine/subscription-fan-out/): the design.
- [Filter reactor firings with CEL](../../computation-graphs/filter-reactor-firings-with-cel/): a recipe for the predicate.
- [Reactor-triggered workflows](../../computation-graphs/reactor-triggered-workflows/): the how-to from the graph side, with the two paths.
- [Tutorial 07 — Event Triggers](../../../tutorials/embed/07-event-triggers/): the in-process `Trigger` alternative.
