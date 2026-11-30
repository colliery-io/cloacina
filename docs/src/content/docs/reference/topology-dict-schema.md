---
title: "Topology Dict Schema"
description: "The Python topology dictionary consumed by ComputationGraphBuilder — node spec, inputs, routing, and terminal nodes."
sidebar:
  order: 10
---

`cloaca.ComputationGraphBuilder(name, reactor=..., graph={...})` takes the keyword argument `graph`. Its value is a **topology dictionary**: a map from a node name to a node spec. This page gives the shape of that dictionary.

## Shape

```python
graph = {
    "<node_name>": {
        "inputs": ["<accumulator_name>", ...],   # optional
        # one of the following (or neither, for a terminal node):
        "next": "<downstream_node>",              # linear edge
        "routes": {"<Variant>": "<node>", ...},   # conditional routing
    },
    ...
}
```

Each key is a node name. In the `with` block of `ComputationGraphBuilder`, you must define a function with the same name and the `@cloaca.node` decorator.

## Node spec keys

| Key | Type | Required | Meaning |
|-----|------|----------|---------|
| `inputs` | `list[str]` | No | The accumulator names that the node reads as cache inputs. Each name must be in the `accumulators` of the reactor. Omit it for a node that gets data only from upstream nodes. |
| `next` | `str` | No | The name of the one downstream node that gets the output of this node. Use `next` or `routes`, not both. |
| `routes` | `dict[str, str]` | No | Conditional routing: a map from an output **variant name** to the downstream node for that variant. Use `routes` or `next`, not both. |

If a node spec has both `routes` and `next`, `ComputationGraphBuilder` uses `routes` and ignores `next`.

A node spec with **neither** `next` nor `routes` is a **terminal node**. The graph result collects its output, and no other node gets it.

## Routing nodes

A node with `routes` must return a `(variant_name, value)` tuple. The `variant_name` (a `str`) selects the route. The downstream node of that route gets `value` (a dict). For example, a node with `"routes": {"Trade": "signal_handler", "NoAction": "audit_logger"}` returns `("Trade", {...})` or `("NoAction", {...})`. If a routing node returns a value that is not a tuple, the traversal fails.

A node without `routes` returns its output value directly.

## Node function arguments

The graph calls each `@cloaca.node` function with positional arguments. The arguments depend on the place of the node in the graph:

- **Entry nodes** (nodes with `inputs`) get one argument **for each declared input**, in the order of `inputs`. For example, `inputs: ["orderbook", "pricing"]` gives `def decision(orderbook, pricing):`. If an input has no data yet, the argument is `None`.
- **Downstream nodes** (reached through `next` or `routes`) get one argument for each upstream node that sent a value. For a routing edge, the argument is the value from the `(variant, value)` tuple of the upstream node. You choose the parameter name. For example, `def signal_handler(signal):`.
- **Order of the arguments:** first the `inputs`, in their order. Then the outputs of the upstream nodes, in the order the upstream nodes are declared in the topology dictionary. For one routing node, the order of its `routes` decides. For example, with `{"b": {"next": "join"}, "a": {"next": "join"}, "join": {}}`, `def join(from_b, from_a):` gets the output of `b` first, on each run.
- **Root nodes of a graph without a reactor** (no `inputs` and no upstream node) get one argument: the task context.

## Validation

`ComputationGraphBuilder` checks the topology when the `with` block exits. It raises an error in these conditions:

- A node in the topology has no `@cloaca.node` function (`AttributeError`).
- A `@cloaca.node` function is not in the topology (`ValueError`).
- You give a `reactor`, and an `inputs` entry is not in the `accumulators` of the reactor (`ValueError`).
- You give no `reactor` (a graph without a trigger), and a node declares `inputs` (`ValueError`).

The constructor also checks the shape of the dictionary. If a node spec is not a dict, or `inputs` is not a list, or `routes` is not a dict, it raises `TypeError`.
If a `next` or `routes` target is not a node of the dictionary, it raises `ValueError` that names the target.

## Example

```python
import cloaca

@cloaca.reactor(name="market_maker", accumulators=["orderbook", "pricing"], mode="when_any")
class MarketMakerReactor:
    pass

with cloaca.ComputationGraphBuilder(
    "market_maker",
    reactor=MarketMakerReactor,
    graph={
        "decision": {
            "inputs": ["orderbook", "pricing"],
            "routes": {"Trade": "signal_handler", "NoAction": "audit_logger"},
        },
        "signal_handler": {},   # terminal
        "audit_logger": {},     # terminal
    },
) as builder:

    @cloaca.node
    def decision(orderbook, pricing):
        if orderbook and orderbook.get("spread", 1.0) < 0.2:
            return ("Trade", {"price": orderbook["mid"]})
        return ("NoAction", {"reason": "spread too wide"})

    @cloaca.node
    def signal_handler(signal):
        return {"executed": True, "price": signal["price"]}

    @cloaca.node
    def audit_logger(reason):
        return {"logged": True, "reason": reason["reason"]}
```

## See also

- [Python API: Computation Graphs](../../reference/python-api/computation-graphs/): the decorators that these nodes use.
- [Computation Graph (Rust reference)](../computation-graphs/): the `graph = { ... }` macro that this dictionary mirrors.
- [Tutorial 10: Your First Computation Graph](../../tutorials/embed/10-computation-graph/): a first example.
