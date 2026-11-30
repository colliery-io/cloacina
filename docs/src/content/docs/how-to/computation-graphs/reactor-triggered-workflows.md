---
title: "Triggering Workflows from Reactor Firings"
description: "How to fan out reactor firings into workflow executions with Cloacina's DB-backed subscription log"
sidebar:
  order: 30
---

The reactor of a computation graph fires when its boundary criteria are true.
By default, a firing calls the graph function in the same process. With
reactor subscriptions, the same firing can also dispatch one or more workflows
asynchronously, and fan the event out across tenants.

This guide describes the registration API, the delivery rules, the retention
limit and the metrics to watch.

## When to use this

Use reactor subscriptions when:

- The traversal of the reactor is one part of a larger workflow, and you want
  downstream **workflows** (with retries, audit and recovery) to act on each firing.
- You need **fan-out**: more than one workflow acts on the same firing, in
  different tenants.
- You need durability: an event must stay after a crash and the runner must
  dispatch it again after a restart.

For a cron schedule only, use `register_cron_workflow`. For glue in one process
with no need for durability, the reactor already runs your graph function in line.

## How it works

```
reactor fires ──► row written to `reactor_firings`
                     │
                     ▼
unified scheduler ──► poll subscriptions ──► dispatch workflow
                                              │
                                              ▼
                                        advance watermark
```

- Each firing writes one `reactor_firings` row. The row holds the boundary cache
  that the graph used, encoded with bincode.
- By default, the unified scheduler polls the subscriptions once a second. It
  dispatches one workflow for each firing that the subscription has not consumed.
  Then it advances the `last_seen_fired_at` of each subscription.
- A background prune deletes firings that are older than the retention window
  (7 days by default).

## Registration

### Python

```python
import cloaca

runner = cloaca.DefaultRunner(database_url)

# Subscribe: run `incident_response` each time `pricing_reactor` fires
# in the `acme` tenant.
sub_id = runner.subscribe_workflow_to_reactor(
    reactor="pricing_reactor",
    workflow="incident_response",
    tenant="acme",  # optional; the default is "public"
)

# Show the subscriptions.
for sub in runner.list_reactor_subscriptions(tenant="acme"):
    print(sub["reactor_name"], "→", sub["workflow_name"])

# Remove the subscription.
runner.unsubscribe_workflow_from_reactor(
    reactor="pricing_reactor",
    workflow="incident_response",
    tenant="acme",
)
```

### Rust

```rust
use cloacina::DefaultRunner;

let runner = DefaultRunner::new(&database_url).await?;

let sub_id = runner
    .subscribe_workflow_to_reactor(
        "pricing_reactor",
        "incident_response",
        Some("acme"),
        None,            // no predicate: dispatch on each firing
    )
    .await?;

let subs = runner
    .list_reactor_subscriptions(Some("acme"))
    .await?;
```

`subscribe_workflow_to_reactor` is **idempotent** on
`(reactor, workflow, tenant)`. A second call updates the row: the predicate of
the later call replaces the earlier one. The watermark does not change.

### In a package

A packaged Rust workflow declares its subscriptions in its `triggers`:
`#[workflow(name = "incident_response", triggers = [reactor("pricing_reactor", when = "...")])]`.
A packaged Python workflow declares them at the top level of its entry module:
`cloaca.workflow(triggers=[cloaca.reactor("pricing_reactor", when="...")])`.
The registry reconciler writes them when it loads the package and deletes them
when you remove the package. See
[Subscribe a workflow to a reactor](../../embed/subscribe-workflow-to-reactor/#in-a-package).

## Filter firings with CEL

A reactor usually fires much more often than you want to dispatch a workflow.
Give an expression in the Common Expression Language
([CEL](https://github.com/google/cel-spec)) as `when` (Python) or as the fourth
argument (Rust). The scheduler evaluates the expression against the firing
payload and dispatches only when the result is `true`. When the result is
`false`, the watermark still advances, so the scheduler does not evaluate that
firing again.

The expression can use these variables:

| Variable   | Meaning                                                      |
|------------|--------------------------------------------------------------|
| `payload`  | A map keyed by boundary source name. The values are decoded from JSON |
| `reactor`  | The reactor name (string)                                    |
| `tenant`   | The tenant ID (string)                                       |

```python
# Dispatch only when the latest quote has a price above 100 in us-east.
runner.subscribe_workflow_to_reactor(
    "pricing_reactor",
    "incident_response",
    tenant="acme",
    when="payload.quote.price > 100 && payload.quote.region == 'us-east'",
)
```

```rust
runner
    .subscribe_workflow_to_reactor(
        "pricing_reactor",
        "incident_response",
        Some("acme"),
        Some("payload.quote.price > 100 && payload.quote.region == 'us-east'"),
    )
    .await?;
```

The runner compiles the expression at subscribe time. If the CEL is not valid,
or it uses a variable other than these three, the call fails at once and writes
no row. Rust returns an `InvalidPredicate` error and Python raises a `ValueError`.

**Errors at evaluation time.** The predicate can give a value that is not a
`bool`, or the evaluation can fail. Then the scheduler does not dispatch the
workflow (fail-closed). It also does not advance the watermark: it tries the
firing again on the next tick. After 5 errors in sequence on the same firing,
the scheduler moves the firing to the dead letters and advances the watermark.
See [Filter reactor firings with CEL](../filter-reactor-firings-with-cel/#fail-closed-evaluation-with-no-silent-data-loss)
for the details and the metrics.

## Input context of the dispatched workflow

The scheduler fills the context of the workflow from the firing payload:

| Key                  | Source                                    |
|----------------------|-------------------------------------------|
| `<source-name>`      | One key for each accumulator source. The value is decoded from JSON if possible; if not, it is the raw bytes, hex-encoded |
| `reactor_name`       | The reactor that fired                    |
| `reactor_firing_id`  | The UUID of the firing row                |
| `reactor_fired_at`   | The time of the firing, RFC 3339          |

If your workflow has external side effects, use `reactor_firing_id` as an
idempotency key.

## Delivery rules: at least once

The scheduler advances the watermark of the subscription *after* a successful
dispatch. If the runner crashes between the dispatch and the watermark advance,
the next poll delivers the same firing again. **Workflows must be idempotent**,
as for cron-triggered workflows.

The scheduler does not try again in the same tick. A dispatch error stops the
drain for *that* subscription only. The watermark does not move, so the scheduler
tries the firing again on the next tick.

:::caution
The retention window (7 days by default) is the limit of the at-least-once
delivery. A subscription can stop or fall behind for longer than the retention
window. Then the prune deletes the firings that are older than the cutoff, and
the subscription never receives them. The design accepts this: unbounded growth
of the firings table is worse than missed events for a stopped subscriber.
:::

To reduce the risk:

- Watch `cloacina_reactor_firings_pruned_total` for sudden increases.
- If a subscriber must stop for long periods (for example, maintenance
  windows), make the retention window longer. You set it on `SchedulerConfig`.
- Do not let the watermark of a subscription become stale. To start again,
  unsubscribe and then subscribe again. A second subscribe call alone keeps the
  watermark.

## Configuration

| Setting | Default | Notes |
|---------|---------|-------|
| `reactor_poll_interval` | `1s` | The interval of the scan of all subscriptions |
| `reactor_poll_batch_limit` | `100` | The maximum number of firings that the scheduler drains for each subscription in one tick |
| `reactor_firings_prune_interval` | `1h` | The interval of the prune |
| `reactor_firings_retention` | `7 days` | The prune deletes firings that are older |

All four settings are fields of `SchedulerConfig`. `DefaultRunner` sets
`reactor_poll_interval` from `trigger_base_poll_interval` of `DefaultRunnerConfig`
(default 1 second). It uses the fixed defaults above for the other three settings.

## Metrics

| Metric | Type | Labels | Notes |
|--------|------|--------|-------|
| `cloacina_reactor_firings_total` | counter | `graph`, `reactor` | One increment for each firing that wrote a row |
| `cloacina_reactor_firings_pruned_total` | counter | — | The sum of the rows that the prune deleted |

The set of reactors bounds the labels, not the request data. Thus the
cardinality of these metrics stays low.

## See also

- [Computation Graph Health](../computation-graph-health/):
  how to watch the health of a reactor
- [Cleaning Up Events](../../embed/cleaning-up-events/):
  the retention rules for the execution side
