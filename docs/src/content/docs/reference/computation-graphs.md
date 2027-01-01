---
title: "Computation Graph Reference"
description: "Reference for the computation graph macros: #[reactor], #[computation_graph], node functions and the accumulator macros"
sidebar:
  order: 35
---

A computation graph is the event-driven data primitive of Cloacina: a DAG of
async node functions that runs when new data arrives from upstream. Two
macros work together:

- **`#[reactor]`** declares a reactor: a named set of accumulators and a firing rule `criteria = when_any(...) | when_all(...)`.
- **`#[computation_graph]`** compiles a module of node functions into one async function. With `trigger = reactor("name")`, it subscribes the graph to a reactor.

The `react = ...` clause of `#[computation_graph]` does not exist now. If you
use it, the macro gives a compile error with a migration message.

This page gives the macros and their rules. The generated API reference
gives the runtime types.

[`cloacina::reactor`](../api/rust/cloacina/reactor/)
has the `ReactorRuntime`, `ReactorHandle`, `InputStrategy`, `ReactionMode` and
the health states. [`cloacina::accumulator`](../api/rust/cloacina/accumulator/)
has the accumulator traits and runtimes.
[`cloacina::computation_graph`](../api/rust/cloacina/computation_graph/) has
the graph scheduler.
[`cloacina-computation-graph`](../api/rust/cloacina-computation-graph/) has
`InputCache`, `SourceName`, `GraphResult`, `GraphError`, `serialize` and
`deserialize`. Python graphs are in the
[Python API](../python-api/computation-graphs/). To package a graph, see the
[package! macro](../package-shell-macro/) and the
[Package Manifest](../package-manifest/).

## Example

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBookData { pub best_bid: f64, pub best_ask: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingData { pub mid_price: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeSignal { pub direction: String, pub price: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoActionReason { pub reason: String }

#[cloacina_macros::reactor(
    name = "market_maker_reactor",
    accumulators = [orderbook, pricing],
    criteria = when_any(orderbook, pricing),
)]
pub struct MarketMakerReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("market_maker_reactor"),
    graph = {
        decision(orderbook, pricing) => {
            Trade -> signal_handler,
            NoAction -> audit_logger,
        },
    }
)]
pub mod market_maker {
    use super::*;

    #[derive(Debug, Clone)]
    pub enum DecisionOutcome {
        Trade(TradeSignal),
        NoAction(NoActionReason),
    }

    pub async fn decision(
        orderbook: Option<&OrderBookData>,
        pricing: Option<&PricingData>,
    ) -> DecisionOutcome {
        let book = match orderbook {
            Some(ob) => ob,
            None => return DecisionOutcome::NoAction(NoActionReason {
                reason: "no order book data".to_string(),
            }),
        };
        let spread = book.best_ask - book.best_bid;
        if spread < 0.20 {
            DecisionOutcome::Trade(TradeSignal {
                direction: "BUY".to_string(),
                price: (book.best_bid + book.best_ask) / 2.0,
            })
        } else {
            DecisionOutcome::NoAction(NoActionReason {
                reason: format!("spread too wide: {:.2}", spread),
            })
        }
    }

    pub async fn signal_handler(signal: &TradeSignal) -> TradeSignal {
        signal.clone()
    }

    pub async fn audit_logger(reason: &NoActionReason) -> NoActionReason {
        reason.clone()
    }
}
```

The macro generates a `match` on the enum. Each arm gives the variant data
to its downstream node, runs it, and adds the result to the terminal
outputs.

## #[reactor]

Put `#[reactor]` on a unit struct. It declares a named reactor: the
accumulator sources that feed it, and the rule that fires its subscribers.
One or more graphs can refer to the same reactor by its `name`.

| Argument | Required | Description |
|----------|----------|-------------|
| `name = "..."` | yes | The reactor name. A graph refers to it with `trigger = reactor("...")`. The runtime registers the reactor under this name. It cannot be empty. |
| `accumulators = [a, b, ...]` | yes | The accumulator source names that the reactor reads. The list cannot be empty. A name given two times is a compile error. |
| `criteria = when_any(...) \| when_all(...)` | yes | The firing rule. The list in the parentheses is optional: `criteria = when_any` means all the accumulators. Each name in the list must be in `accumulators`. |
| `from = "..."`, `constructor = "..."` | no | A reference to a WASM reactor constructor. Set both or neither. The `evaluate` of the constructor then replaces `criteria` as the firing rule. |
| `config = { key = value, ... }` | no | The config of the reactor constructor, bound by name at load. Valid only with `constructor`. |
| `grants = { ... }` | no | The tenant capability grants of the reactor constructor. Valid only with `constructor`. |
| `runtime = "wasm" \| "native"` | no | The trust-tier pin of the reactor constructor. Valid only with `constructor`. |

Another argument is a compile error.

`when_any` fires when **one or more** of the listed sources have new data.
`when_all` fires only when **all** the listed sources have new data. The rule
reads only the accumulators of the `criteria` list, in an embedded and in a
packaged build. With `accumulators = [alpha, beta]` and
`criteria = when_all(alpha)`, the reactor fires each time `alpha` has new
data; new data on `beta` alone updates the cache and does not fire. The graph
gets the last value of each accumulator. An empty list, or a list of every
accumulator, reads all of them.

A reactor constructor works in an embedded build and in a packaged build. In a
packaged build, the package records the reference, and the host loads the
member from the providers in the package. The member is of a WASM or a native
provider. On a server without `--single-trust` it runs in the worker of the
reactor, on an agent of the tenant.

A server without `--single-trust` runs a reactor, its accumulators and the
graphs bound to it in one worker process on an agent of the tenant. A
value into an accumulator, a checkpoint and the queue of a `sequential`
reactor have size limits there. See
[Reactors on agents](../../explanation/service/execution-agent-fleet/#reactors-on-agents).

The macro keeps the struct. It emits an `impl cloacina_computation_graph::Reactor`
block with the constants `NAME`, `ACCUMULATORS` and `REACTION_MODE`, and an
`inventory::submit!` of `ReactorEntry`.

## #[computation_graph]

Put `#[computation_graph]` on a module of async node functions. It reads the
topology, checks it at compile time, and generates a compiled async
function. The macro accepts only the fields `trigger` and `graph`. You must
set `graph`. A field given two times is a compile error.

### `trigger`

`trigger = reactor("my_reactor")` subscribes the graph to the reactor named
`my_reactor`. That is the `name = "..."` of a `#[reactor]` in the crate,
or in a dependency that the runtime registry loads. Without `trigger`, the graph is
[trigger-less](#trigger-less-graphs). The macro does not compare the graph
with the reactor: the reconciler checks the binding at load time. The cache
inputs of the entry nodes must be accumulators of the reactor.

### `graph`

The `graph` attribute declares the topology in a small language inside
braces. Each line declares edges between nodes.

```rust
graph = {
    entry(source_a, source_b) -> downstream,   // linear edge; cache inputs in parentheses
    downstream -> terminal,
    decision(alpha) => {                       // routing edge: the node returns an enum
        Trade -> signal_handler,
        NoAction -> audit_logger,
    },
}
```

- `entry(source_name)`: the names in the parentheses are cache inputs from
  the input cache.
- `->`: a linear edge. The output of the left node is an input of the right
  node. Each line must have `->` or `=>`; a bare node name is a compile
  error.
- `=>`: a routing edge. The node returns a Rust enum. Each
  `Variant -> target` sends one variant to one downstream node, which gets a
  reference to the inner data of the variant. A routing edge with no variant
  is a compile error.
- **After a route**: a route target can have downstream nodes, and one of them
  can route again. Such a node runs only when the routing node takes its route. It can also
  use the output of a node that is not after a route. A node that gets values
  from two routes is a compile error: a traversal takes one route of each
  routing node.
- **Fan-out**: a node can be the source of two or more edges. It runs one
  time, and each downstream node gets a reference to the same output.
- **Fan-in**: two or more nodes can feed one node. It gets each upstream
  output as a separate argument.
- The macro sorts the nodes in topological order, so each node runs after
  its upstream nodes. A node with no outgoing edge is a terminal node.

### Generated function

The macro generates `pub async fn {module_name}_compiled(cache: &InputCache) -> GraphResult`.
It runs all nodes in topological order, and returns the terminal outputs in
`GraphResult::Completed { outputs, outputs_json, terminal_names }`. `outputs`
holds the typed values. `outputs_json` holds a JSON copy of each value; if a
terminal value does not serialize, its JSON copy is `null`. `terminal_names`
holds the name of the terminal node of each output, in the same order. A
routing graph runs the terminal nodes of one branch only, so it gives fewer
outputs than it has terminal nodes.

The macro emits an `inventory::submit!` of `ComputationGraphEntry`, with
`trigger_reactor` set to the name of the reactor. The reconciler gets the
accumulators and the mode from the reactor at load time. In an embedded
build, `Runtime::seed_from_inventory()` registers each reactor and graph at
startup. In a packaged build, the `package!()` shell reads the entries when
the host loads the library. You do not call a registration function. See
[Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/).

### Trigger-less graphs

A graph with no `trigger` is trigger-less. A workflow task invokes it with
`#[task(invokes = computation_graph("name"))]`.

- The compiled function takes `context: &Context<Value>`, not an input cache.
- An entry node gets the context as its first argument, for example
  `(ctx: &Context<Value>)`.
- A cache input in the topology is a compile error.
- Each terminal value must implement `Serialize`. The graph converts it to a
  `serde_json::Value`. If the conversion fails, the graph panics.
- The macro registers a `TriggerlessGraphEntry` with the names of the
  terminal nodes.

```rust
#[cloacina_macros::computation_graph(graph = { entry -> output })]
pub mod enrich {
    use super::*;

    pub async fn entry(ctx: &Context<Value>) -> u64 {
        ctx.get("count").and_then(|v| v.as_u64()).unwrap_or(0)
    }

    pub async fn output(count: &u64) -> u64 {
        count + 1
    }
}
```

## Node functions

Each `fn` item in a `#[computation_graph]` module is a node. Write each node
as a `pub async fn`. Each node in the topology must have a function in the
module. Each function in the module must be in the topology, so put helper
functions outside the module. The module must have inline content
(`mod name { ... }`, not `mod name;`).

| Node | Parameters | Returns |
|------|------------|---------|
| Entry node | one `Option<&T>` for each cache input, in the order of the topology | its output type |
| Interior or terminal node | one `&T` for each upstream node; cache inputs come first, as `Option<&T>` | its output type; a terminal output goes into `GraphResult::Completed { outputs, .. }` |
| Routing node | as above | an enum whose variants hold data |

The `Option` of a cache input is `None` when the source has no data in the
cache. When the cached bytes do not deserialize to `T`, the traversal ends
with `GraphError::Deserialization`, which names the input, and no node runs.

Put `#[node(blocking)]` on a node to run it with
`tokio::task::spawn_blocking`, for CPU-heavy work that would block the
worker threads of the async runtime. If a blocking node panics, the graph
returns `GraphError::NodeExecution`.

**Type constraints:**

- A cache input type must implement `DeserializeOwned`. The cache keeps
  bincode bytes, in all build profiles.
- A terminal type must be `Send + 'static`. If it implements `Serialize`,
  `outputs_json` holds its JSON copy.
- The compiled function returns a `Send` future, so each value that a node
  holds across an `.await` must be `Send`.
- A routing enum needs no `Serialize` or `Deserialize`. It exists only in
  one run of the graph.

## Accumulator macros

An accumulator is a long-running process. It reads events from a source and
sends serialized boundaries to the reactor. The function name of each
accumulator is its source name. All the accumulator macros emit an
`AccumulatorEntry` in each build mode. The generated struct exists only in
an embedded build; in a packaged build, the host gives the accumulator
runtime.

| Macro | Function | Generates |
|-------|----------|-----------|
| `#[passthrough_accumulator]` | `fn name(event: E) -> O` | `{Name}Accumulator`, an `Accumulator` |
| `#[polling_accumulator(interval = "5s", timeout = "10s")]` | `async fn name() -> Option<O>` | `{Name}Accumulator`, a `PollingAccumulator`. In a packaged build, a `PollingAccumulatorEntry` with the poll function. `timeout` is optional: the time limit of one poll in a package, 60 seconds by default |
| `#[batch_accumulator(flush_interval = "10s", max_buffer_size = 100)]` | `fn name(events: Vec<E>) -> Option<O>` | `{Name}Accumulator`, a `BatchAccumulator`, with `config()` |
| `#[stream_accumulator(type = "kafka", topic = "...", group = "...")]` | `fn name(event: E) -> O` | `{Name}Accumulator`, with the stream backend config |
| `#[state_accumulator(capacity = 10)]` | `fn name() -> VecDeque<T>`, with a body | `{Name}StateAccumulator`, with `create()` and `name()` |

- **Passthrough**: the generated `process()` reads each event as JSON into
  the parameter type, and drops an event that does not parse. The macro
  takes no attributes, and ignores attributes that you give it.
- **Polling**: always set `interval`, with the suffix `ms`, `s` or `m`.
- **Batch**: always set `flush_interval`; `max_buffer_size` is optional. The
  generated `process_batch` reads each event as JSON and drops each event
  that does not parse. The runtime never calls it with an empty batch. A
  flush starts on the `flush_interval` timer and on a full buffer. At
  shutdown, the events of the buffer stay in the store for the next start.
  With no store, the runtime flushes them. After a kill, a batch can run
  again: see [A restart with events in the buffer](../../how-to/computation-graphs/accumulator-types/#a-restart-with-events-in-the-buffer).
- **Stream**: always set `type` and `topic`. `group` defaults to
  `{fn_name}_group`. `state = T` takes a type with `Serialize` and
  `Deserialize`. The function then takes `(event, &mut T)`, and
  `new(initial_state)` makes the struct. The state goes to the checkpoint of
  the accumulator after each event and comes back at start. The generated `process()` reads
  each event as JSON and drops each event that does not parse.
- **State**: always set `capacity`. A state accumulator keeps a bounded
  `VecDeque<T>` of past values. It saves the list at each write and loads it
  at startup. It sends the full list to the reactor as its boundary. On an
  agent the full list is one value, under the value limit.

  A capacity above 0
  is a limit: the accumulator removes the oldest value. Below 0 (for example
  -1) is no limit. `0` is write only: the accumulator sends no history.

## Topology validation

The macros do these checks at compile time:

| Check | Error |
|-------|-------|
| Each node in the graph has a function in the module | `"node 'X' is referenced in the graph topology but no function with that name exists in the module"` |
| Each function in the module is in the graph | `"function 'X' exists in the module but is not referenced in the graph topology. ..."` |
| The graph has no cycle | `"cycle detected in graph: nodes involved in cycle: X, Y"` |
| The graph has one or more entry nodes | `"computation graph has no entry nodes (all nodes have incoming edges — possible cycle)"` |
| Each routing edge has one or more variants | `"routing edge must have at least one variant"` |
| Each line has `->` or `=>` | `"expected '->' or '=>' after node 'X'. ..."` |
| No `trigger` or `graph` field given two times | `"duplicate 'trigger' field"`, `"duplicate 'graph' field"` |
| The `graph` field is present | `"missing 'graph' field"` |
| No other field | `"unknown field 'X', expected 'trigger' or 'graph'"` |
| A trigger-less graph has no cache inputs | `"trigger-less computation graphs cannot declare cache inputs ..."` |
| A valid reaction mode (on the reactor) | `"unknown reaction mode 'X', expected 'when_any' or 'when_all'"` |
