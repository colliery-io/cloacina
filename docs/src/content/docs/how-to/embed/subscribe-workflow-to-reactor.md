---
title: "Subscribe a workflow to a reactor"
description: "Start a workflow on each firing of a reactor through a subscription in the database. Durable, at-least-once, with an optional CEL filter."
sidebar:
  order: 18
---

This recipe starts a **workflow** each time a named **reactor** fires. The connection is a subscription that the runner keeps in the database. The subscription stays after a restart. The runner delivers each firing at least once. A CEL (Common Expression Language) predicate can filter the firings.

Use a subscription when a reactor already correlates the upstream events, and the workflow must run when the reactor fires. Use it also when durability is important, or when more than one workflow, in different tenants, must act on the same firing.

## Background

A **reactor** publishes firings. It does not know its subscribers. Each subscriber names the reactor that it uses. More than one subscriber can use one reactor:

| Path | Mechanism | Use when |
|---|---|---|
| **In-process path** | `#[computation_graph(trigger = reactor("name"))]` | The subscriber is a computation graph, and you want the lowest latency. |
| **Subscription in the database** (this recipe) | `runner.subscribe_workflow_to_reactor(...)` | The subscriber is a workflow, and you want durability. |

The in-process path runs the graph inside the loop of the reactor. For the database path, the reactor writes one row to `reactor_firings` for each firing. The row holds the value of each source that the graph used. A poll loop of the runner reads these rows and starts the subscribed workflows. Then it moves the watermark (`last_seen_fired_at`) of each subscription forward.

A reactor writes rows to `reactor_firings` only if it has a database and a tenant:

- A reactor that `cloacina-server` hosts has both.
- A reactor in a `ComputationGraphScheduler` that you give to `runner.set_graph_scheduler(...)` has both. The runner gives the scheduler its database and its tenant (`public` by default). A reactor with no tenant writes its firings under the tenant of the runner. Call `set_graph_scheduler` before you load the reactors.
- A graph that you start with `EmbeddedGraph::spawn` has no database, and its reactor writes no rows.
- An embedded reactor has the default [size limits](../../../explanation/service/execution-agent-fleet/#size-limits): one value of 8 KiB at most. `EmbeddedGraph::spawn_with_limits` and `ComputationGraphScheduler::with_limits` change them.

When the runner gives the scheduler its database, the reactors and accumulators of the scheduler also keep their state in that database. A scheduler that you made with `ComputationGraphScheduler::with_dal` keeps its own database.

[Subscription fan-out](../../../explanation/engine/subscription-fan-out/) gives the design: why the database, what at-least-once means, and how the two paths work together.

## Prerequisites

- The name of a reactor, from a `#[reactor(...)]` declaration. [Tutorial 10](../../../tutorials/embed/10-computation-graph/) shows the reactor side.
- A workflow to start on the firings of the reactor.
- A `DefaultRunner` on the database that receives the firings of the reactor. In embedded use, the reactor runs in the `ComputationGraphScheduler` that you gave to `runner.set_graph_scheduler(...)`.

`subscribe_workflow_to_reactor` does not check that the reactor or the workflow exists. If the name is wrong, the subscription never fires. You manage subscriptions only through the runner API. There is no `package.toml` section and no HTTP route for them.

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
        Ok(())
    }
}
```

The runner gives the workflow a context with these keys:

| Key | Value |
|---|---|
| one key for each source | The value of that source in the firing. [The value of a source](#the-value-of-a-source) gives its form. |
| `reactor_name` | The name of the reactor. |
| `reactor_firing_id` | The UUID of the firing. |
| `reactor_fired_at` | The time of the firing, in RFC 3339 format. |

#### The value of a source

The workflow and the `when` predicate get the same value:

| Accumulator | Value |
|---|---|
| `passthrough` and `stream`, in a package | The event, as JSON. |
| `polling`, in a package | The value that the poll function returned, as JSON. |
| `batch`, in a package | A JSON list of the events of the batch. |
| `state`, in a package | A JSON list of the events that the buffer holds, the oldest first. |
| An accumulator with a factory of your own, in embedded use | A hex string of the boundary in bincode. It is JSON if the factory implements `boundary_to_json` or `boundary_is_json`. |

The form of a packaged source is the same for Rust and Python, and for a reactor in the server and on an agent. An event that you inject through the API, and the `inputs` of a manual fire, give the same form.

A `when` cannot read a field of a hex string. If a `when` names such a source, the runner writes a warning with the name of the source. When the evaluation fails, the subscription also keeps the text in `last_predicate_error`.

In embedded use, implement `boundary_to_json` on your `AccumulatorFactory` when the accumulator has an `Output` type of its own. Decode the boundary to that type:

```rust
impl AccumulatorFactory for QuoteFactory {
    fn boundary_to_json(&self, boundary: &[u8]) -> Option<serde_json::Value> {
        let quote: Quote = cloacina::computation_graph::types::deserialize(boundary).ok()?;
        serde_json::to_value(quote).ok()
    }

    // fn spawn(...)
}
```

Implement `boundary_is_json` in its place when the `Output` of the accumulator is a `Vec<u8>` with JSON text:

```rust
impl AccumulatorFactory for QuoteFactory {
    fn boundary_is_json(&self) -> bool {
        true
    }

    // fn spawn(...)
}
```

The factories in `cloacina::computation_graph::packaging_bridge`, for example `PassthroughAccumulatorFactory`, do this already.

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

In Python, the signature is `subscribe_workflow_to_reactor(reactor, workflow, tenant=None, *, when=None)`. It returns the subscription ID:

```python
runner.subscribe_workflow_to_reactor("pricing_reactor", "price_signal_processing")
```

The call is idempotent on `(reactor, workflow, tenant)`. A second call updates the subscription: the predicate of the later call replaces the earlier predicate. The watermark does not change.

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

A reactor fires at the rate of its accumulators, so a workflow can get many more executions than it needs. To start the workflow only for some firings, give a [CEL](https://github.com/google/cel-spec) predicate. Cloacina uses [`cel-rust`](https://crates.io/crates/cel), a subset that is close to the spec. The runner evaluates the predicate before it writes an execution row, so use it in place of a filter in the first task.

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
    when="payload.quote.price > 100 && payload.quote.region == 'us-east'",
)
```

The predicate can use these variables:

- `payload`: a map with one key for each source of the firing. The values are those that the workflow gets ([The value of a source](#the-value-of-a-source)). For a `quote` source, use `payload.quote.price`.
- `reactor`: the name of the reactor, as a string.
- `tenant`: the tenant of the subscription, as a string.

More example predicates:

```cel
tenant == "prod" && reactor == "pricing_reactor"
has(payload.user_id) && size(payload.actions) > 5
payload.items.exists(i, i.price > 100)
```

The runner **validates the predicate when you subscribe**. If the CEL is not valid, or it uses a different variable (for example `tennant`), the call fails. The runner then writes nothing to the database. Rust returns an `InvalidPredicate` error and Python raises a `ValueError`. The predicate can use a comprehension variable, such as `i` above.

The runner evaluates the compiled predicate on each firing. A predicate that walks a large nested payload adds cost on a reactor that fires often.

#### Fail-closed evaluation

The runner does not start the workflow if the predicate fails. This is fail-closed. But the runner does not discard the firing:

| Result | Dispatch | Watermark |
|---|---|---|
| `true` | yes | moves forward after the dispatch |
| `false` | no | moves forward: the runner does not evaluate the firing again |
| error, or a value that is not a bool | no | **held**: the runner tries the firing again at the next poll |

Each error increments `cloacina_reactor_predicate_errors_total{reactor}`, and the runner logs a warning with the subscription ID, the firing ID and the expression. After 5 errors in sequence on one firing, the runner moves it to the **dead letters**. It marks the subscription as degraded, increments `cloacina_reactor_predicate_dead_letters_total{reactor}` and logs an error. Then it moves the watermark forward, so one bad firing cannot stop the subscription.

A degraded subscription has `predicate_degraded` set. `predicate_error_count`, `last_predicate_error`, `last_predicate_error_at` and `predicate_error_firing_id` record the dropped firing. The next successful evaluation clears the degraded marker. The `last_predicate_error*` fields stay as history. These fields are on the `reactor_trigger_subscriptions` row, and `list_reactor_subscriptions` returns them.

To prevent the error path, guard the predicate so that it always returns a bool:

```cel
has(payload.value) && payload.value > 100
```

`has()` returns a bool and never gives an error. A guarded predicate gives `false` (skip and move forward), not an error. Use a guard when a missing field means "not of interest". Do not use a guard when a missing field means that an upstream part has failed.

The example `examples/features/computation-graphs/filtered-reactor` shows a complete filtered subscription. Run it with `angreal demos features filtered-reactor`.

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

## Delivery: at least once

The runner moves the watermark forward *after* a successful dispatch. If the runner crashes between the dispatch and the watermark move, the next poll delivers the same firing again. **Workflows must be idempotent.** A dispatch error stops the drain for that subscription only, and the runner tries the firing again on the next poll.

Use `reactor_firing_id` as an idempotency key, with a unique constraint or an upsert downstream:

```rust
let firing_id = ctx
    .get("reactor_firing_id")
    .and_then(|v| v.as_str())
    .ok_or_else(|| TaskError::ValidationFailed {
        message: "context missing reactor_firing_id".to_string(),
    })?
    .to_string();
upsert_alert(&firing_id, ctx).await?; // a second delivery changes nothing
```

:::caution
The retention of `reactor_firings` (7 days) is the limit of the at-least-once delivery. If a subscription stops or falls behind for longer, the prune deletes the older firings, and the subscription never receives them. Watch `cloacina_reactor_firings_pruned_total` for sudden increases. To start a stale subscription again, unsubscribe and then subscribe again. A second subscribe call alone keeps the watermark. Cloacina has no replay of old firings.
:::

## Settings

| Setting | Default | Notes |
|---|---|---|
| `reactor_poll_interval` | 1 s | The interval of the scan of all subscriptions. `DefaultRunner` sets it from `trigger_base_poll_interval` of `DefaultRunnerConfig`. A shorter interval gives a lower latency and more load on the database. |
| `reactor_poll_batch_limit` | 100 | The maximum number of firings for each subscription in one poll. |
| `reactor_firings_prune_interval` | 1 hour | The interval at which the runner deletes old `reactor_firings` rows. |
| `reactor_firings_retention` | 7 days | The prune deletes rows that are older than this. |

All four settings are fields of `SchedulerConfig`. `DefaultRunner` uses the fixed defaults for the last three: you cannot change them on `DefaultRunnerConfig`. The [Configuration Reference](../../../reference/configuration/) gives all the settings of the runner.

## Metrics

- `cloacina_reactor_firings_total{graph, reactor}`: the firings that a reactor writes to the database.
- `cloacina_reactor_firings_pruned_total`: the firings that the prune loop deletes.
- `cloacina_workflows_total{status, reason, workflow, tenant}`: one increment for each execution of the workflow.

The [Metrics Catalog](../../../reference/metrics-catalog/) gives all the metrics.

## See also

- [Tutorial 07: Event Triggers](../../../tutorials/embed/07-event-triggers/): the `Trigger` trait, for a workflow that starts on a custom poll, event or file watch.
