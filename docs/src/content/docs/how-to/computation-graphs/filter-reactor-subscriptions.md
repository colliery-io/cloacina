---
title: "Filter Reactor Subscriptions (Python)"
description: "Attach a CEL predicate to a workflow's reactor subscription so only matching firings dispatch."
sidebar:
  order: 20
---

When you subscribe a workflow to a reactor, each firing dispatches the workflow
by default. To dispatch only on firings that match, give a predicate in the
Common Expression Language (CEL). This page is the Python form of
[Filter reactor firings with CEL](../filter-reactor-firings-with-cel/).

## Subscribe with a filter

`DefaultRunner.subscribe_workflow_to_reactor` takes the optional keyword-only
argument `when`. It is a CEL expression that the scheduler evaluates against each firing:

```python
import cloaca

runner = cloaca.DefaultRunner("sqlite:///app.db")

# No filter: each reactor firing dispatches the workflow.
runner.subscribe_workflow_to_reactor("pricing", "alert_workflow")

# With a filter: only a firing where the predicate is true dispatches.
runner.subscribe_workflow_to_reactor(
    "pricing",
    "alert_workflow",
    when="payload.pricing.price > 100 && payload.pricing.region == 'us-east'",
)
```

Signature:

```python
subscribe_workflow_to_reactor(
    reactor: str,
    workflow: str,
    tenant: str | None = None,
    *,
    when: str | None = None,
) -> str
```

If you do not give `tenant`, the runner uses `"public"`. The call is an upsert on
`(reactor, workflow, tenant)`: a later `when` replaces the earlier one.

## What the predicate sees

The CEL expression uses these variables:

| Variable | Type | Meaning |
|----------|------|---------|
| `payload` | dict | The boundary data of the firing. The top-level keys are the accumulator source names. The nested keys are the fields of that source. For example, for a `pricing` accumulator, use `payload.pricing.price` |
| `reactor` | str | The name of the reactor |
| `tenant` | str | The tenant |

## Semantics

- If the predicate gives **false**, the scheduler does not dispatch the workflow.
  The watermark of the subscription still advances, so the scheduler does not
  deliver the firing again.
- If the CEL expression is not valid, the call raises a `ValueError` at
  subscribe time and writes no row.

The predicate language, the fail-closed evaluation and the idempotency rules are
the same as in Rust. See the
[Rust how-to](../filter-reactor-firings-with-cel/)
for the details.

## See also

- [Filter Reactor Firings with CEL (Rust)](../filter-reactor-firings-with-cel/)
- [Subscription Fan-out](../../../explanation/engine/subscription-fan-out/)
