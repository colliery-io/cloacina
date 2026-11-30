---
title: "Computation Graphs"
description: "Python API reference for computation graph builders, nodes, and accumulators"
sidebar:
  order: 55
---

A computation graph is a directed acyclic graph (DAG) of nodes.
A workflow is a set of tasks that a runner executes.
A graph is different: its reactor fires it when accumulators deliver data and the firing criterion is met.
Each traversal sends the results through a fixed topology of nodes.

The Python API has the same model as the Rust computation graph system.
Python uses decorators and a context manager class in place of macros and modules.

## ComputationGraphBuilder

`ComputationGraphBuilder` is a context manager.
It declares the name of the graph, the reactor that fires it, and the topology.
In the `with` block, you define the node functions with the `@cloaca.node` decorator.
When the block ends, `ComputationGraphBuilder` makes sure that each node in the topology has a function, and that each function is in the topology.
Then `ComputationGraphBuilder` registers the graph.

The firing criterion is its own primitive: a class with the `@cloaca.reactor` decorator.
Give the reactor class to `ComputationGraphBuilder` with `reactor=`.

### Constructor

```python
cloaca.ComputationGraphBuilder(name, *, graph, reactor=None)
```

**Parameters:**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `name` | `str` | Yes | The unique name of the graph. The runtime uses it to find the graph. |
| `graph` | `dict` | Yes | The topology dict. It maps the node names to their configuration. See [Topology Dict](#topology-dict). |
| `reactor` | class with `@cloaca.reactor` | No | The reactor that fires this graph. Its `accumulators` and `mode` control when the graph fires. If you omit it, the graph has **no trigger**. A task with `@cloaca.task(invokes=...)` or a call to `builder.execute()` runs it. |

If `reactor` is not a class with the `@cloaca.reactor` decorator, the constructor raises `TypeError`.

The signature also accepts the old `react={...}` argument.
If you give it, the constructor always raises `ValueError`.
The error message tells you to use `reactor=`.

**Graphs with no trigger:** if you omit `reactor`, no node can declare `inputs=[...]`.
Cache inputs exist only when a reactor feeds the graph.
A graph with no trigger gets its data from the `Context` of the task that invokes it, or from the `execute()` argument.
If a node declares `inputs`, `ComputationGraphBuilder` raises `ValueError` at the end of the `with` block.

**Returns:** A `ComputationGraphBuilder` object, for use as a context manager

**Example:**
```python
import cloaca

@cloaca.reactor(
    name="pricing_pipeline_reactor",
    accumulators=["orderbook"],
    mode="when_any",
)
class PricingPipelineReactor:
    pass

with cloaca.ComputationGraphBuilder(
    "pricing_pipeline",
    reactor=PricingPipelineReactor,
    graph={
        "ingest": {"inputs": ["orderbook"], "next": "compute_spread"},
        "compute_spread": {"next": "format_output"},
        "format_output": {},
    },
) as builder:
    # Define the @cloaca.node functions here ...
    pass
```

### Reaction Criteria

The `mode` and the `accumulators` of the reactor control when the graph fires.

| Key | Type | Required | Description |
|-----|------|----------|-------------|
| `name` | `str` | Yes | The name of the reactor. It must not be empty. |
| `accumulators` | `list[str]` | Yes | The names of the accumulators that feed this reactor. The list must not be empty and must not contain a name two times. Each name identifies an accumulator function. |
| `mode` | `str` | No | `"when_any"` (the default): fire when one of the accumulators delivers new data. `"when_all"`: fire only when each accumulator has delivered at least one value. |

If a value is not valid, the decorator raises `ValueError`.
The decorator sets the class attributes `NAME`, `ACCUMULATORS` and `REACTION_MODE`.

**Example:**
```python
# Fire when one of the two sources delivers data
@cloaca.reactor(name="market_reactor", accumulators=["orderbook", "pricing"], mode="when_any")
class MarketReactor:
    pass

# Fire only after each source has delivered at least one time
@cloaca.reactor(name="market_reactor_strict", accumulators=["orderbook", "pricing"], mode="when_all")
class MarketReactorStrict:
    pass
```

### Topology Dict

The `graph` parameter is a dict.
Each key is the name of a node.
Each value is a dict that controls how data goes into and out of that node.

| Key | Type | Required | Description |
|-----|------|----------|-------------|
| `inputs` | `list[str]` | No | The accumulator names that this node reads from the input cache. Use it only on entry nodes. |
| `next` | `str` | No | The name of the downstream node for a linear edge (an edge with no condition). |
| `routes` | `dict[str, str]` | No | The map from variant names to downstream node names, for conditional routing. |

Use `next` or `routes`, not both.
If a node has both, `ComputationGraphBuilder` uses `routes` and ignores `next`.
A node with no `next` and no `routes` is a **terminal node**.
Its return value is the output of the graph.
If a value has the wrong type, `ComputationGraphBuilder` raises `TypeError`.

**Linear topology example:**
```python
graph={
    "ingest":         {"inputs": ["orderbook"], "next": "compute_spread"},
    "compute_spread": {"next": "format_output"},
    "format_output":  {},  # terminal
}
```

**Routing topology example:**
```python
graph={
    "decision": {
        "inputs": ["orderbook", "pricing"],
        "routes": {
            "Trade": "signal_handler",
            "NoAction": "audit_logger",
        },
    },
    "signal_handler": {},  # terminal on the Trade branch
    "audit_logger":   {},  # terminal on the NoAction branch
}
```

### Properties

#### `NAME`

The name of the graph (str).
Use the `ComputationGraphBuilder` object as the handle in `@cloaca.task(invokes=...)`.

### Methods

#### `__enter__()` / `__exit__()`

These methods are the context manager protocol.
`__enter__` starts the graph context, so that `@cloaca.node` can register functions.
`__exit__` checks the topology against the registered nodes and builds the internal executor.

**Raises:**
- `AttributeError`: a node name in the topology has no `@cloaca.node` function.
- `ValueError`: a `@cloaca.node` function is not in the topology.
- `ValueError`: a graph with no trigger declares `inputs`.
- `ValueError`: a node names a cache input that is not in the `accumulators` of the reactor.

#### `execute(inputs)`

This method runs the graph one time, synchronously, with the given input data.

```python
builder.execute(inputs)
```

**Parameters:**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `inputs` | `dict[str, dict]` | Yes | The map from accumulator names to their data. Use the names in the `accumulators` list of the reactor. An entry node gets `None` for each input that is not in this dict. |

**Returns:** The return value of the last terminal node that ran, or `None` if no terminal node ran

**Raises:**
- `ValueError`: you call `execute()` before the `with` block ends.
- `ValueError`: the traversal fails, for example when a node raises an exception.

**Example:**
```python
with cloaca.ComputationGraphBuilder("pricing_pipeline", ...) as builder:
    # ... define the nodes ...
    pass

# Run the graph after the with block
result = builder.execute({"orderbook": {"best_bid": 100.50, "best_ask": 100.55}})
print(result)  # {"message": "Mid: 100.52, Spread: 5.0 bps", ...}
```

#### `__repr__()`

This method returns a text form of the object.

```python
repr(builder)
# "ComputationGraphBuilder(name='pricing_pipeline', nodes=3)"
```

---

## @cloaca.node

The `@cloaca.node` decorator registers a function as a node of the active `ComputationGraphBuilder`.
Use it only inside a `with ComputationGraphBuilder(...) as builder:` block.

### Signature

```python
@cloaca.node
def node_name(arg1, arg2, ...):
    ...
```

**Parameters:**

| Parameter | Type | Description |
|-----------|------|-------------|
| `func` | `callable` | The function to register. The function name must be the same as a key in the `graph` topology dict. |

**Returns:** The function, with no change

**Raises:**
- `ValueError`: the decorator is outside a `ComputationGraphBuilder` context manager.

### Node Types

The position of a node in the topology sets its role.
The decorator does not set the role.
There are three types of node.

#### Entry Nodes

An entry node has `"inputs"` in its topology configuration.
It gets one positional argument for each source in `"inputs"`, from the input cache.
If a source has no data yet, the argument is `None`.

```python
# Topology: "ingest": {"inputs": ["orderbook", "pricing"], "next": "analyze"}
@cloaca.node
def ingest(orderbook, pricing):
    """Each parameter is a source name from 'inputs'."""
    if orderbook is None:
        return {"spread": 0.0}
    spread = orderbook["best_ask"] - orderbook["best_bid"]
    return {"spread": spread}
```

In a graph with no trigger, a node with no upstream node and no `inputs` is a root node.
A root node gets the `Context` of the task as its only argument.

#### Interior Nodes

An interior node has a `"next"` or a `"routes"` key and no `"inputs"`.
It gets the return value of its upstream node as a positional argument.

**Linear interior node:**
```python
# Topology: "compute_spread": {"next": "format_output"}
@cloaca.node
def compute_spread(input_data):
    """Gets the dict that the upstream node returns."""
    spread_bps = (input_data["spread"] / input_data["mid_price"]) * 10_000
    return {"spread_bps": spread_bps, "mid_price": input_data["mid_price"]}
```

**Routing interior node (returns a tuple):**
```python
# Topology: "decision": {"inputs": [...], "routes": {"Trade": ..., "NoAction": ...}}
@cloaca.node
def decision(orderbook, pricing):
    """A routing node must return a (variant_name, payload_dict) tuple."""
    if orderbook is None:
        return ("NoAction", {"reason": "no data"})
    return ("Trade", {"direction": "BUY", "price": 100.0})
```

#### Terminal Nodes

A terminal node has no `"next"` and no `"routes"` in its topology configuration.
It gets the output of the upstream node.
Its return value is the result of the graph.

```python
# Topology: "format_output": {}
@cloaca.node
def format_output(input_data):
    """The return value is the result of builder.execute()."""
    return {"message": f"Spread: {input_data['spread_bps']:.1f} bps"}
```

### Return Value Requirements

| Node Type | Return Type | Description |
|-----------|-------------|-------------|
| Entry node | `dict` | The downstream node gets it as its argument |
| Linear interior node | `dict` | The downstream node gets it as its argument |
| Routing node | `tuple[str, dict]` | The first item is the variant name. It must be a key in `"routes"`. The second item is the payload that goes to the selected branch |
| Terminal node | `dict` | The return value of `builder.execute()` |

If a routing node does not return a tuple of two items, the traversal fails.

### Validation

When the `with` block ends, `ComputationGraphBuilder` does two checks:

1. Each node name in the `graph` topology must have a `@cloaca.node` function with the same name.
2. Each `@cloaca.node` function must be a key in the `graph` topology.

If check 1 fails, `ComputationGraphBuilder` raises `AttributeError`.
If check 2 fails, `ComputationGraphBuilder` raises `ValueError`.

---

## Accumulator Decorators

An accumulator is between a data source and the computation graph.
It receives events, and can transform them or keep them in a buffer.
It then emits the values that the entry nodes use.
In a packaged deployment, the runtime manages the accumulators.
In tutorials and tests, you can call the decorated function directly.

The function name of each accumulator is its **source name**.
The source name must be in the `accumulators` list of the reactor and in the `inputs` lists of the topology.

You can declare the typed shape of the boundary of an accumulator.
The web UI and the inject and fire APIs then show typed forms.
To do this, put the Python-only `@cloaca.boundary_schema(field=type, ...)` decorator above the accumulator decorator:

```python
@cloaca.boundary_schema(bid=float, ask=float)
@cloaca.passthrough_accumulator
def orderbook(event): ...
```

At runtime, `boundary_schema` does nothing and returns the function.
The compiler reads it from the source when it builds the package.
The supported types are `str`, `int`, `float`, `bool`, `list` and `dict`.

### @cloaca.passthrough_accumulator

This decorator registers a function as a passthrough accumulator.
It transforms each event into one value and keeps no buffer.

```python
@cloaca.passthrough_accumulator
def source_name(event):
    ...
```

**Parameters:** None (bare decorator)

**Function Signature:**

| Parameter | Type | Description |
|-----------|------|-------------|
| `event` | `dict` | The incoming event |

**Returns:** A `dict` for the graph, or `None` to drop the event

**Example:**
```python
@cloaca.passthrough_accumulator
def pricing(event):
    """Transform a pricing event into the format of the graph."""
    return {"price": event["mid_price"], "change_pct": 0.0}

# Call it directly (tutorials and tests)
processed = pricing({"mid_price": 101.25})
result = builder.execute({"pricing": processed})
```

### @cloaca.stream_accumulator

This decorator registers a function as a stream accumulator.
In a packaged deployment, a stream accumulator gets its messages from a streaming backend, for example Kafka.

```python
@cloaca.stream_accumulator(type=..., topic=..., group=..., provider=..., constructor=...)
def source_name(event):
    ...
```

**Parameters (keyword-only):**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `type` | `str` | Yes | The type of the stream backend, for example `"kafka"` |
| `topic` | `str` | Yes | The topic to subscribe to |
| `group` | `str` | No | The consumer group name |
| `provider` | `str` | No | The constructor provider that gives the stream source, as `name` or `name@version`, for example `"cloacina-provider-kafka"` |
| `constructor` | `str` | No | The constructor of the provider. The default is `"kafka_source"`. |

The decorator puts these values in the configuration of the accumulator.
In a packaged deployment, a stream source always comes from a constructor provider that the package includes.
The configuration of the accumulator must then have a `provider` key: give `provider=`,
or set `provider` in the `[[metadata.accumulators]]` entry of the manifest.
A manifest entry for the accumulator replaces the configuration of the decorator.
Without a `provider` key, the stream accumulator fails when the runtime starts it.

**Function Signature:**

| Parameter | Type | Description |
|-----------|------|-------------|
| `event` | `dict` | A deserialized message from the stream |

**Returns:** A `dict` for the graph, or `None` to drop the message

**Example:**
```python
@cloaca.stream_accumulator(type="kafka", topic="market.orderbook", group="mm-group")
def orderbook(event):
    """Receive order book updates from Kafka."""
    return {
        "best_bid": event["bid"],
        "best_ask": event["ask"],
        "timestamp": event["ts"],
    }
```

### @cloaca.polling_accumulator

This decorator registers a function as a polling accumulator.
The runtime calls the function at a fixed interval to get data for the graph.

```python
@cloaca.polling_accumulator(interval=...)
def source_name():
    ...
```

**Parameters (keyword-only):**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `interval` | `str` | Yes | The poll interval as a duration string, for example `"5s"`, `"100ms"` or `"1m"` |

**Function Signature:** The function takes no arguments.

**Returns:** A `dict` for the graph, or `None` for no change in this interval.

**On a server:** if the server runs without `--single-trust`, the poll function runs on an agent of the tenant.
The agent does one poll for each interval.
The return value must be JSON.
Module globals stay only while the worker process of the agent that runs the polls stays.
See [polling accumulators on agents](../../../explanation/service/execution-agent-fleet/#polling-accumulators-on-agents).

**Example:**
```python
@cloaca.polling_accumulator(interval="5s")
def system_metrics():
    """Poll the system metrics every 5 seconds."""
    return {
        "cpu_usage": get_cpu_percent(),
        "memory_mb": get_memory_usage(),
    }
```

### @cloaca.batch_accumulator

This decorator registers a function as a batch accumulator.
The accumulator keeps events in a buffer.
It flushes the buffer to the graph when the buffer gets to `max_buffer_size`, or when `flush_interval` ends.
The first of these two conditions causes the flush.

```python
@cloaca.batch_accumulator(flush_interval=..., max_buffer_size=...)
def source_name(events):
    ...
```

**Parameters (keyword-only):**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `flush_interval` | `str` | Yes | The maximum time to keep events before a flush, for example `"10s"` or `"500ms"` |
| `max_buffer_size` | `int` | No | The maximum number of events in the buffer before a flush. If you omit it, only the interval causes a flush. |

**Function Signature:**

| Parameter | Type | Description |
|-----------|------|-------------|
| `events` | `list[dict]` | The events in the buffer |

**Returns:** A `dict` for the graph, usually an aggregate of the batch

**Example:**
```python
@cloaca.batch_accumulator(flush_interval="10s", max_buffer_size=100)
def trade_events(events):
    """Aggregate trade events every 10 seconds or every 100 events."""
    total_volume = sum(e["volume"] for e in events)
    avg_price = sum(e["price"] for e in events) / len(events)
    return {
        "total_volume": total_volume,
        "avg_price": avg_price,
        "trade_count": len(events),
    }
```

### @cloaca.state_accumulator

This decorator registers a function as a **state** accumulator.
A state accumulator is a queue with a limit.
It receives values and stores them in the database at each write.
It emits the full list of kept values as the boundary, so a graph can use its own past output.
It is the same as the Rust `#[state_accumulator(capacity = …)]`.

```python
@cloaca.state_accumulator(capacity=...)
def source_name(values):
    ...
```

**Parameters (keyword-only):**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `capacity` | `int` | Yes | `> 0`: a limit. When the queue is full, the accumulator removes the oldest entry. `< 0`: no limit. `0`: write only. The accumulator emits no history. |

**Example:**
```python
@cloaca.state_accumulator(capacity=100)
def signal_history(values):
    """Gets the kept history of signals."""
    return {"history": values}
```

### Accumulator Comparison

| Decorator | Buffer | Emits on | Use |
|-----------|--------|----------|-----|
| `@passthrough_accumulator` | None | Each event | One-to-one transforms with low latency |
| `@stream_accumulator` | None | Each message from the stream backend | Subscriptions to Kafka and similar backends |
| `@polling_accumulator` | None | Each interval | Data that you fetch at intervals (APIs, sensors) |
| `@batch_accumulator` | Yes | Interval or buffer size | Aggregates, reduction of high event rates |
| `@state_accumulator` | Stored, with a capacity limit | Each write. It emits all kept history | Feedback loops, rolling windows |

---

## Graph Execution

### Synchronous execution (tutorials and tests)

After the `with` block ends, call `builder.execute()` to run the graph synchronously.
Tutorials and tests use this method.

```python
with cloaca.ComputationGraphBuilder("my_graph", ...) as builder:
    # ... define the nodes ...
    pass

result = builder.execute({"source_name": {"key": "value"}})
```

The `inputs` dict maps source names to data.
Use the accumulator names from the `accumulators` list of the reactor as keys.
The return value is the output of the terminal node.

### Execution by the runtime (packaged deployment)

In a packaged deployment, the runtime runs the graph:

1. It starts each accumulator of the reactor.
2. It puts the accumulator output into the input cache.
3. The reactor checks its mode (`when_any` or `when_all`) at each cache update.
4. When the criterion is met, the reactor fires the graph.

You do not call `execute()`.
See the [Packaging tutorial](../../../tutorials/service/04-packaging/) to deploy computation graphs.

---

## Complete Examples

### Linear graph

This graph has three nodes.
It reads order book data, calculates the spread in basis points and formats the output.

```python
import cloaca

# 1. Define the accumulator
@cloaca.passthrough_accumulator
def orderbook(event):
    return {"best_bid": event["bid"], "best_ask": event["ask"]}

# 2. Declare the reactor that fires the graph
@cloaca.reactor(
    name="pricing_pipeline_reactor",
    accumulators=["orderbook"],
    mode="when_any",
)
class PricingPipelineReactor:
    pass

# 3. Declare the topology and define the nodes
with cloaca.ComputationGraphBuilder(
    "pricing_pipeline",
    reactor=PricingPipelineReactor,
    graph={
        "ingest":         {"inputs": ["orderbook"], "next": "compute_spread"},
        "compute_spread": {"next": "format_output"},
        "format_output":  {},
    },
) as builder:

    @cloaca.node
    def ingest(orderbook):
        if orderbook is None:
            return {"spread": 0.0, "mid_price": 0.0}
        spread = orderbook["best_ask"] - orderbook["best_bid"]
        mid_price = (orderbook["best_ask"] + orderbook["best_bid"]) / 2.0
        return {"spread": spread, "mid_price": mid_price}

    @cloaca.node
    def compute_spread(input_data):
        mid = input_data["mid_price"]
        if mid == 0:
            return input_data
        spread_bps = (input_data["spread"] / mid) * 10_000
        return {"spread_bps": spread_bps, "mid_price": mid}

    @cloaca.node
    def format_output(input_data):
        return {
            "message": f"Mid: {input_data['mid_price']:.2f}, "
                       f"Spread: {input_data['spread_bps']:.1f} bps",
        }

# 4. Run the graph
raw_event = {"bid": 100.50, "ask": 100.55}
processed = orderbook(raw_event)
result = builder.execute({"orderbook": processed})
print(result["message"])
# Mid: 100.52, Spread: 5.0 bps
```

### Routing graph with two sources

This graph has two inputs.
It decides to trade or not, and sends the result to one of two handlers.

```python
import cloaca

@cloaca.passthrough_accumulator
def orderbook(event):
    return event

@cloaca.passthrough_accumulator
def pricing(event):
    return event

@cloaca.reactor(
    name="market_maker_reactor",
    accumulators=["orderbook", "pricing"],
    mode="when_any",
)
class MarketMakerReactor:
    pass

with cloaca.ComputationGraphBuilder(
    "market_maker",
    reactor=MarketMakerReactor,
    graph={
        "decision": {
            "inputs": ["orderbook", "pricing"],
            "routes": {
                "Trade": "signal_handler",
                "NoAction": "audit_logger",
            },
        },
        "signal_handler": {},
        "audit_logger": {},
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

# Narrow spread -> Trade
result = builder.execute({
    "orderbook": {"best_bid": 100.00, "best_ask": 100.10},
    "pricing": {"mid_price": 100.05},
})
print(result)  # {"executed": True, "message": "BUY @ 100.00"}

# Wide spread -> NoAction
result = builder.execute({
    "orderbook": {"best_bid": 99.50, "best_ask": 100.50},
    "pricing": {"mid_price": 100.00},
})
print(result)  # {"logged": True, "reason": "spread too wide: 1.00"}
```

---

## Error Handling

```python
import cloaca

@cloaca.reactor(name="src_reactor", accumulators=["src"], mode="when_any")
class SrcReactor:
    pass

# Error: @cloaca.node outside a builder context
try:
    @cloaca.node
    def orphan_node(data):
        return data
except ValueError as e:
    print(f"Context error: {e}")
    # "@cloaca.node must be used inside a ComputationGraphBuilder context manager"

# Error: the topology names a node that has no function
try:
    with cloaca.ComputationGraphBuilder(
        "broken_graph",
        reactor=SrcReactor,
        graph={"missing_node": {"inputs": ["src"]}},
    ) as builder:
        pass  # no @cloaca.node defined
except AttributeError as e:
    print(f"Missing node: {e}")
    # "topology references node 'missing_node' but no @cloaca.node function ..."

# Error: a decorated function is not in the topology
try:
    with cloaca.ComputationGraphBuilder(
        "extra_graph",
        reactor=SrcReactor,
        graph={"ingest": {"inputs": ["src"]}},
    ) as builder:
        @cloaca.node
        def ingest(src):
            return src

        @cloaca.node
        def extra_function(data):
            return data
except ValueError as e:
    print(f"Extra node: {e}")
    # "function 'extra_function' was decorated with @cloaca.node but does not appear ..."

# Error: execute before the with block ends
try:
    result = builder.execute({"src": {"key": "value"}})
except ValueError as e:
    print(f"Not built: {e}")
    # "graph '...' not built yet — call execute after the 'with' block exits"

# Error: a routing node returns the wrong type.
# A routing node must return a (str, dict) tuple.
# If it returns a plain dict, execute() raises ValueError.
```

---

## Related

- **[Computation Graph Tutorials](../../../tutorials/embed/10-computation-graph/)**: tutorials for linear graphs, accumulators and routing
- **[WorkflowBuilder](../workflow-builder/)**: the class that builds workflows of tasks (a different execution model)
- **[DefaultRunner](../runner/)**: runs workflows of tasks, not computation graphs
