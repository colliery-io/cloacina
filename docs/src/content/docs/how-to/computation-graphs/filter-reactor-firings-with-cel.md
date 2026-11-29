---
title: "Filter reactor firings with CEL"
description: "Attach a CEL predicate to a workflow's reactor subscription so only firings matching the predicate cause a workflow execution (CLOACI-T-0602)."
sidebar:
  order: 60
---

A reactor fires at the rate of its accumulators: on each boundary and each source tick. A workflow that subscribes to the reactor can thus get many more executions than it needs. Each reactor subscription can carry a predicate in the Common Expression Language (CEL). The scheduler dispatches the workflow only for a firing where the predicate gives `true`. For a firing where the predicate gives `false`, the scheduler advances the watermark and does not try again. For a firing where the predicate gives an error, the scheduler holds the firing and tries again (see [Fail-closed evaluation](#fail-closed-evaluation-with-no-silent-data-loss)).

Use this filter in place of a filter in the first task of the workflow. The scheduler evaluates the predicate before it writes an execution row.

## Prerequisites

- A reactor that fires. You declare it with `#[reactor(...)]` or with the runtime API.
- A workflow that subscribes to that reactor (see [Subscribe a workflow to a reactor](../../embed/subscribe-workflow-to-reactor/)).
- Knowledge of CEL ([cel-spec](https://github.com/google/cel-spec)). Cloacina uses [`cel-rust`](https://crates.io/crates/cel), a subset that is close to the spec.

## Steps

### 1. Subscribe with a predicate

The predicate is part of the subscription row, not of the workflow declaration. Subscribe through the runner API and give the CEL expression as the fourth argument:

```rust
runner
    .subscribe_workflow_to_reactor(
        "pricing_reactor",       // reactor name
        "alert_workflow",        // workflow name
        Some("public"),          // tenant ID (None gives "public")
        Some("payload.value > 100"),  // CEL predicate
    )
    .await?;
```

For a subscription with no filter, give `None` as the fourth argument. Then each firing dispatches the workflow. The call is idempotent on `(reactor_name, workflow_name, tenant_id)`: a second subscribe replaces the predicate.

You manage reactor subscriptions only through the runner API. There is no `package.toml` section and no HTTP route for them. In Rust, use `runner.subscribe_workflow_to_reactor(...)` as above. In Python, use `runner.subscribe_workflow_to_reactor(reactor, workflow, tenant=None, *, when=None)` and give the predicate in `when`.

### 2. Verify

Fire the reactor. Then make sure that only the firings that match the predicate make executions of the workflow.

The example `examples/features/computation-graphs/filtered-reactor/` does these steps from end to end. It writes four firings with the values `[50, 150, 80, 200]`, and two `alert_workflow` executions occur. To run it, use this command:

```sh
angreal demos features filtered-reactor
```

## CEL variables

The scheduler evaluates the predicate against three top-level variables:

| Variable | Type | Notes |
|---|---|---|
| `payload` | object | The payload of the firing. Its top-level keys are the accumulator source names of the reactor. The values are the boundary values, decoded from JSON |
| `reactor` | string | The name of the reactor that fired |
| `tenant` | string | The tenant of the firing |

Example predicates:

```cel
payload.value > 100
```

Fire only when the latest boundary of the source `value` is more than 100.

```cel
payload.symbol == "BTC" && payload.price > 50000
```

Fire only for BTC price events above a limit. The reactor must have the accumulator sources `symbol` and `price`.

```cel
tenant == "prod" && reactor == "pricing_reactor"
```

A simple test predicate. It matches each firing of that reactor for that tenant.

```cel
has(payload.user_id) && size(payload.actions) > 5
```

Check that a field is present and check the size of a collection before the dispatch.

## Compile time and evaluation time

The runner compiles the predicate one time, when you subscribe. If the predicate is not valid, `subscribe_workflow_to_reactor` returns an error. You thus find the error when you subscribe, not at each firing.

A predicate that uses a variable other than `payload`, `reactor` and `tenant` also gives an error at subscribe time. For example, `tennant == 'acme'` is valid CEL, but no value binds `tennant`, so the predicate would never match. A comprehension variable is permitted: `payload.items.exists(i, i.price > 100)` binds `i` itself.

The scheduler evaluates the compiled predicate on each firing, in the poll cycle of the subscription. A CEL evaluation is fast, but it has a cost. A predicate that walks a large nested payload adds cost on a reactor that fires often.

## Fail-closed evaluation, with no silent data loss

A predicate can give an error at firing time. For example, `payload.missing_field > 0` fails on a payload with no `missing_field`, and an expression can return a value that is not a bool. Such a predicate never dispatches the workflow. The scheduler does not discard the firing:

| Result | Dispatch | Watermark |
|---|---|---|
| `true` | yes | advances after the dispatch |
| `false` | no (filtered) | advances: the scheduler saw and rejected the firing |
| error | no (fail-closed) | **held**: the scheduler tries the firing again on the next poll tick |

The number of attempts has a limit. After 5 errors in sequence on the same firing, the scheduler moves that firing to the dead letters and advances the watermark. Thus a firing that always breaks the predicate cannot block the subscription.

You can see these signals:

- `cloacina_reactor_predicate_errors_total{reactor}`: one increment for each evaluation error.
- `cloacina_reactor_predicate_dead_letters_total{reactor}`: one increment for each firing that goes to the dead letters.
- One `warn` log for each error, and one `error` log for each dead letter. Each log has the subscription ID, the firing ID and the expression, cut to a short length.
- These columns of the `reactor_trigger_subscriptions` row, which `list_reactor_subscriptions` also returns: `predicate_degraded`, `predicate_error_count`, `predicate_error_firing_id`, `last_predicate_error`, `last_predicate_error_at`. The next successful evaluation clears `predicate_degraded`. The `last_predicate_error*` fields stay as history.

To prevent the error path, guard the predicate so that it always returns a bool:

```cel
has(payload.value) && payload.value > 100
```

`has()` returns a bool and never gives an error. The comparison on the right runs only if the field exists. A guarded predicate gives `false` (skip and advance), not an error. Use a guard when a missing field means "not of interest". Do not use a guard when a missing field means that an upstream part is broken.

## Idempotency key recipe

A filtered subscription still delivers at least once (see [Subscription fan-out](../../../explanation/engine/subscription-fan-out/) for the failure modes). To make the workflow idempotent, get a key from the firing in the first task of the workflow:

```rust
#[task]
pub async fn process_firing(ctx: &mut Context<Value>) -> Result<(), TaskError> {
    let firing_id = ctx
        .get("reactor_firing_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| TaskError::ValidationFailed {
            message: "context missing reactor_firing_id".to_string(),
        })?
        .to_string();

    // Upsert keyed on firing_id: a second delivery changes nothing.
    upsert_alert(&firing_id, ctx).await?;
    Ok(())
}
```

The scheduler writes `reactor_firing_id`, `reactor_name` and `reactor_fired_at` into the context of each workflow that a reactor dispatches. Use the firing ID with a unique constraint or an upsert downstream. Then a second delivery changes nothing.

## Out of scope

- **How to write the workflow trigger.** See [Subscribe a workflow to a reactor](../../embed/subscribe-workflow-to-reactor/).
- **The full semantics of the CEL language.** See the [cel-spec](https://github.com/google/cel-spec) and the [`cel-rust`](https://docs.rs/cel/) docs.
- **A filter for a graph in the same process.** The filter is part of the subscription table. A graph declared with `#[computation_graph(trigger = reactor("..."))]` gets each firing.

## See also

- [Subscribe a workflow to a reactor](../../embed/subscribe-workflow-to-reactor/): the subscription with no filter.
- [Subscription fan-out](../../../explanation/engine/subscription-fan-out/): durability and at-least-once delivery.
- `examples/features/computation-graphs/filtered-reactor/`: the example from end to end.
