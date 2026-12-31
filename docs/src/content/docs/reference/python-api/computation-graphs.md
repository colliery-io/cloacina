---
title: "Computation Graphs"
description: "Python API reference for computation graph builders, nodes, and accumulators"
sidebar:
  order: 55
---

A computation graph is a directed acyclic graph (DAG) of nodes. Its reactor
fires it when accumulators deliver data and the firing criterion is met. Each
traversal sends the results through a fixed topology of nodes. The Python API
has the same model as the Rust [computation graph](../../computation-graphs/)
macros. Decorators and a context manager class take the place of the macros.

```python
import cloaca

@cloaca.passthrough_accumulator
def orderbook(event):
    return event

@cloaca.passthrough_accumulator
def pricing(event):
    return event

@cloaca.reactor(name="market_maker_reactor", accumulators=["orderbook", "pricing"], mode="when_any")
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
        if orderbook is None:
            return ("NoAction", {"reason": "no order book data"})
        spread = orderbook["best_ask"] - orderbook["best_bid"]
        if spread < 0.20:
            return ("Trade", {"direction": "BUY", "price": orderbook["best_bid"]})
        return ("NoAction", {"reason": f"spread too wide: {spread:.2f}"})

    @cloaca.node
    def signal_handler(signal):
        return {"executed": True, "message": f"{signal['direction']} @ {signal['price']:.2f}"}

    @cloaca.node
    def audit_logger(reason):
        return {"logged": True, "reason": reason["reason"]}

result = builder.execute({
    "orderbook": {"best_bid": 100.00, "best_ask": 100.10},
    "pricing": {"mid_price": 100.05},
})
print(result)  # {"executed": True, "message": "BUY @ 100.00"}
```

## ComputationGraphBuilder

`ComputationGraphBuilder` is a context manager. It declares the name of the
graph, the reactor that fires it, and the topology. In the `with` block, you
define the node functions with the `@cloaca.node` decorator. At the end of
the block, it checks the topology against the node functions and registers
the graph.

### Constructor

```python
cloaca.ComputationGraphBuilder(name, *, graph, reactor=None)
```

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `name` | `str` | Yes | The unique name of the graph. The runtime uses it to find the graph. |
| `graph` | `dict` | Yes | The topology dict. See [Topology Dict](#topology-dict). |
| `reactor` | class with `@cloaca.reactor` | No | The reactor that fires this graph. If you omit it, the graph has **no trigger**. A task with `@cloaca.task(invokes=...)` or a call to `builder.execute()` runs it. |

If `reactor` is not a class with the `@cloaca.reactor` decorator, the
constructor raises `TypeError`. The signature also accepts the old
`react={...}` argument. If you give it, the constructor always raises
`ValueError`, with a message that tells you to use `reactor=`.

**Graphs with no trigger:** if you omit `reactor`, no node can declare
`inputs`: cache inputs exist only when a reactor feeds the graph. A graph
with no trigger gets its data from the `Context` of the task that invokes it,
or from the `execute()` argument.

The `NAME` property is the name of the graph (str). Use the
`ComputationGraphBuilder` object as the handle in
`@cloaca.task(invokes=...)`. `repr(builder)` gives
`ComputationGraphBuilder(name='<name>', nodes=<number of nodes>)`.

### `execute(inputs)`

Runs the graph one time, synchronously, after the `with` block ends.
Tutorials and tests use it; in a packaged deployment, the runtime runs the
graph and you do not call `execute()`.

- `inputs` (`dict[str, dict]`): the map from accumulator names (the
  `accumulators` of the reactor) to their data. An entry node gets `None` for
  each input that is not in this dict.
- **Returns:** the return value of the last terminal node that ran, or `None`
  if no terminal node ran.
- **Raises:** `ValueError` if you call it before the `with` block ends. It
  also raises `ValueError` if the traversal fails, for example when a node
  raises an exception or a routing node returns a plain dict.

## @cloaca.reactor

The firing criterion is its own primitive: a class with the `@cloaca.reactor`
decorator. Give the class to `ComputationGraphBuilder` with `reactor=`.

| Key | Type | Required | Description |
|-----|------|----------|-------------|
| `name` | `str` | Yes | The name of the reactor. It must not be empty. |
| `accumulators` | `list[str]` | Yes | The names of the accumulators that feed this reactor. The list must not be empty and must not contain a name two times. |
| `mode` | `str` | No | `"when_any"` (the default): fire when one of the accumulators delivers new data. `"when_all"`: fire only when each accumulator has delivered at least one value. |

If a value is not valid, the decorator raises `ValueError`. The decorator
sets the class attributes `NAME`, `ACCUMULATORS` and `REACTION_MODE`.

In a packaged deployment, the runtime starts each accumulator of the
reactor and puts its output into the input cache. The reactor checks its
mode at each cache update, and fires the graph when the criterion is met.
See the [Packaging tutorial](../../../tutorials/service/04-packaging/).

## Triggers in a graph module

The module of a graph package can declare triggers with
[`@cloaca.trigger`](../trigger/). A trigger fires the workflow of another
package, which `on` names. To fire the graph, use its reactor.

A package runs one graph. The build and the load warn of each other graph: see
[One graph in each package](../../../how-to/embed/packaging-python-workflows/#one-graph-in-each-package).

A graph package has no workflow. If its module calls
`cloaca.workflow(triggers=[...])`, the build of the package fails, and the
message names the reactor. Put the subscription and its tasks in a workflow
package.

## Topology Dict

The `graph` argument maps each node name to a node spec:

```python
graph = {
    "<node_name>": {
        "inputs": ["<accumulator_name>", ...],   # optional
        # one of the following (or neither, for a terminal node):
        "next": "<downstream_node>",              # linear edge
        "routes": {"<Variant>": "<node>", ...},   # conditional routing
    },
}
```

| Key | Type | Required | Description |
|-----|------|----------|-------------|
| `inputs` | `list[str]` | No | The accumulator names that the node reads from the input cache. Each name must be in the `accumulators` of the reactor. Omit it for a node that gets data only from upstream nodes. |
| `next` | `str` | No | The one downstream node, for a linear edge (an edge with no condition). |
| `routes` | `dict[str, str]` | No | Conditional routing: a map from an output **variant name** to the downstream node for that variant. |

Use `next` or `routes`, not both. If a node has both,
`ComputationGraphBuilder` uses `routes` and ignores `next`. A node with no
`next` and no `routes` is a **terminal node**: the graph result collects its
output, and no other node gets it.

The constructor checks the shape of the dictionary. If a node spec is not a
dict, `inputs` is not a list, or `routes` is not a dict, it raises
`TypeError`.

### Node function arguments

The graph calls each `@cloaca.node` function with positional arguments. The
arguments depend on the place of the node in the graph:

- **Entry nodes** (nodes with `inputs`) get one argument **for each declared
  input**, in the order of `inputs`. For example, `inputs: ["orderbook",
  "pricing"]` gives `def decision(orderbook, pricing):`. If an input has no
  data yet, the argument is `None`.
- **Downstream nodes** (reached through `next` or `routes`) get one argument
  for each upstream node that sent a value. For a routing edge, the argument
  is the value from the `(variant, value)` tuple of the upstream node. You
  choose the parameter name.
- **Order of the arguments:** first the `inputs`, in their order. Then the
  outputs of the upstream nodes, in the order of the upstream nodes in the
  topology dictionary. For one routing node, the order of its `routes`
  decides. For example, with `{"b": {"next": "join"}, "a": {"next": "join"},
  "join": {}}`, `def join(from_b, from_a):` gets the output of `b` first, on
  each run.
- **Root nodes of a graph without a reactor** (no `inputs` and no upstream
  node) get one argument: the task context.

### Return values

| Node | Return type | Description |
|------|-------------|-------------|
| Entry or linear node | `dict` | The downstream node gets it as its argument |
| Routing node | `tuple[str, dict]` | The first item is the variant name, a key of `routes`. The downstream node of that route gets the second item |
| Terminal node | `dict` | The result of the graph, and of `builder.execute()` |

If a routing node does not return a tuple of two items, the traversal fails.

### Which nodes run

A node with no upstream node runs on each traversal. A node with one or more
upstream nodes runs only when one or more of them sent a value to it:

- A route that the routing node did not select sends no value. Its target
  node does not run, and the nodes after that node do not run.
- A node that did not run sends no value.
- A node that gets values from two or more routes, or from a route and
  another node, runs when one of them sent a value. It gets one argument for
  each value that it got. For example, with `"decide": {"routes": {"A": "a",
  "B": "b"}}`, `"a": {"next": "join"}` and `"b": {"next": "join"}`, a
  traversal that selects `B` calls `join` with one argument: the output of
  `b`. Declare the parameters of such a node as `*args` when the count can
  change.

## @cloaca.node

`@cloaca.node` (a bare decorator) registers a function as a node of the
active `ComputationGraphBuilder`. The function name must be a key of the
`graph` topology dict. The decorator gives back the function with no change.
Outside a `with ComputationGraphBuilder(...)` block, it raises `ValueError`.
The position of a node in the topology sets its role; the decorator does not.

## Validation

At the end of the `with` block, `ComputationGraphBuilder` raises an error in
these conditions:

- A node in the topology has no `@cloaca.node` function (`AttributeError`).
- A `@cloaca.node` function is not in the topology (`ValueError`).
- You give a `reactor`, and an `inputs` entry is not in the `accumulators` of the reactor (`ValueError`).
- You give no `reactor` (a graph without a trigger), and a node declares `inputs` (`ValueError`).

The constructor also checks each `next` and `routes` target. A target that is
not a node of the `graph` dict raises `ValueError`, which names the target.

## Accumulator decorators

An accumulator is between a data source and the computation graph. It
receives events, can transform them or keep them in a buffer, and emits the
values that the entry nodes use. In a packaged deployment, the runtime
manages the accumulators. In tutorials and tests, you can call the decorated
function directly.

The function name of each accumulator is its **source name**. The source
name must be in the `accumulators` list of the reactor and in the `inputs`
lists of the topology.

| Decorator | Function | Returns |
|-----------|----------|---------|
| `@cloaca.passthrough_accumulator` (bare) | `(event: dict)`. Transforms each event into one value; no buffer. | A `dict`, or `None` to drop the event |
| `@cloaca.stream_accumulator(type, topic, group=None, provider=None, constructor=None)` | `(event: dict)`: a deserialized message from the stream backend | A `dict`, or `None` to drop the message |
| `@cloaca.polling_accumulator(interval)` | `()`: the runtime calls it at each interval | A `dict`, or `None` for no change in this interval |
| `@cloaca.batch_accumulator(flush_interval, max_buffer_size=None)` | `(events: list[dict])`: the events in the buffer | A `dict`, usually an aggregate of the batch |
| `@cloaca.state_accumulator(capacity)` | `(values)`: the full list of kept values | A `dict` |

The arguments of the decorators are keyword-only:

- **`stream_accumulator`**: `type` (required, for example `"kafka"`), `topic`
  (required), `group` (the consumer group), `provider` (the constructor
  provider, as `name` or `name@version`) and `constructor` (default
  `"kafka_source"`). The decorator puts these values in the configuration of
  the accumulator. In a packaged deployment, a stream source always comes from
  a constructor provider that the package includes. Thus the configuration
  must have a `provider` key: give `provider=`, or set `provider` in the
  `[[metadata.accumulators]]` entry of the manifest. Without a `provider`
  key, the stream accumulator fails when the runtime starts it.

  A manifest entry for the accumulator replaces the configuration of the
  decorator. With no manifest entry, a packaged graph uses the kind and the
  configuration of the decorator.
- **`polling_accumulator`**: `interval` (required), a duration string such as
  `"5s"`, `"100ms"` or `"1m"`. If the server runs without `--single-trust`,
  the poll function runs in the worker of its reactor, on an agent of the
  tenant. It runs one poll for each interval. The return value must be JSON, and
  module globals stay only while that worker process stays. See
  [reactors on agents](../../../explanation/service/execution-agent-fleet/#reactors-on-agents).
- **`batch_accumulator`**: `flush_interval` (required, for example `"10s"`)
  and `max_buffer_size`. The accumulator flushes the buffer to the graph
  when the buffer gets to `max_buffer_size` or when `flush_interval` ends,
  the first of the two. Without `max_buffer_size`, only the interval causes
  a flush.
- **`state_accumulator`**: `capacity` (required). A state accumulator is a
  queue with a limit. It stores the values in the database at each write.
  It emits the full list of kept values as the boundary, so a graph can use
  its own past output. It is the same as the Rust
  `#[state_accumulator(capacity = …)]`.

  A `capacity` above 0 is a limit: when the queue is full, the accumulator
  removes the oldest entry. Below 0 is no limit. `0` is write only, with no
  history.

### Boundary schema

To declare the typed shape of the boundary of an accumulator, put the
Python-only `@cloaca.boundary_schema(field=type, ...)` decorator above the
accumulator decorator. The web UI and the inject and fire APIs then show
typed forms.

```python
@cloaca.boundary_schema(bid=float, ask=float)
@cloaca.passthrough_accumulator
def orderbook(event): ...
```

At runtime, `boundary_schema` does nothing and returns the function. The
compiler reads it from the source when it builds the package. The supported
types are `str`, `int`, `float`, `bool`, `list` and `dict`.

## Related

- **[Computation Graph Tutorials](../../../tutorials/embed/10-computation-graph/)**: tutorials for linear graphs, accumulators and routing
- **[Computation Graph (Rust reference)](../../computation-graphs/)**: the `graph = { ... }` macro that the topology dict mirrors
- **[DefaultRunner](../runner/)**: runs workflows of tasks, not computation graphs
