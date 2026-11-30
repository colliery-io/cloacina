---
title: "Computation Graph Reference"
description: "Complete reference for computation graph macros, types, and APIs"
sidebar:
  order: 35
---

A computation graph is the event-driven data primitive of Cloacina. A graph is a DAG of async node functions. The graph runs when new data arrives from upstream. Two macros work together:

- **`#[reactor]`** declares a reactor: a named set of accumulators and a firing rule `criteria = when_any(...) | when_all(...)`.
- **`#[computation_graph]`** compiles a module of node functions into one async function. With `trigger = reactor("name")`, it subscribes the graph to a reactor.

The `react = ...` clause of `#[computation_graph]` does not exist now. If you use it, the macro gives a compile error with a migration message. Declare the reactor on its own, and refer to it by its name.

```rust
use cloacina::computation_graph::types::{serialize, GraphResult, InputCache, SourceName};
use cloacina::computation_graph::accumulator::{
    accumulator_runtime, shutdown_signal, Accumulator,
    AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender,
};
use cloacina::computation_graph::reactor::{
    CompiledGraphFn, InputStrategy, ReactionCriteria, Reactor,
};
```

---

## #[reactor] Macro

Put the `#[reactor]` attribute macro on a unit struct. The macro declares a named reactor: the accumulator sources that feed it, and the rule that fires its subscribers. One or more `#[computation_graph]` declarations can refer to the same reactor by its `name`.

### Full Syntax

```rust
#[cloacina_macros::reactor(
    name = "my_reactor",
    accumulators = [alpha, beta],
    criteria = when_any(alpha, beta),
)]
pub struct MyReactor;
```

### Arguments

| Argument | Required | Description |
|----------|----------|-------------|
| `name = "..."` | yes | The reactor name. A graph refers to it with `trigger = reactor("...")`. The runtime registers the reactor under this name. It cannot be empty. |
| `accumulators = [a, b, ...]` | yes | The accumulator source names that the reactor reads. The list cannot be empty. A name given two times is a compile error. |
| `criteria = when_any(...) \| when_all(...)` | yes | The firing rule. See the table below. The list in the parentheses is optional. `criteria = when_any` means all the accumulators. Each name in the list must be in `accumulators`. |
| `from = "..."`, `constructor = "..."` | no | A reference to a WASM reactor constructor. Set both or neither. The `evaluate` of the constructor then replaces `criteria` as the firing rule. |
| `config = { key = value, ... }` | no | The config of the reactor constructor, bound by name at load. Valid only with `constructor`. |
| `grants = { ... }` | no | The tenant capability grants of the reactor constructor. Valid only with `constructor`. |
| `runtime = "wasm" \| "native"` | no | The trust-tier pin of the reactor constructor. Valid only with `constructor`. |

Another argument is a compile error.

| Mode | Syntax | Behavior |
|------|--------|----------|
| `when_any` | `criteria = when_any(alpha, beta)` | The reactor fires when **one or more** of the listed sources have new data. |
| `when_all` | `criteria = when_all(alpha, beta)` | The reactor fires only when **all** the listed sources have new data. |

The mode reads only the accumulators in the `criteria` list, in an embedded and in a packaged build. With `accumulators = [alpha, beta]` and `criteria = when_all(alpha)`, the reactor fires each time `alpha` has new data; new data on `beta` alone updates the cache and does not fire. The graph gets the last value of each accumulator. An empty list, or a list of every accumulator, reads all of them.

A reactor constructor works only in an embedded build. In a packaged build (`feature = "packaged"`), `from` and `constructor` are a compile error: the host does not load a reactor constructor of a package. A packaged reactor fires on its `criteria`.

### Emitted Code

The macro keeps the struct. It also emits these items:

- an `impl cloacina_computation_graph::Reactor` block with the constants `NAME`, `ACCUMULATORS` and `REACTION_MODE`
- an `inventory::submit!` of `ReactorEntry`, so that the runtime registry finds the reactor at startup

Refer to `#[computation_graph]` below for the `trigger = reactor("name")` clause.

---

## #[computation_graph] Macro

Put the `#[computation_graph]` attribute macro on a module with async node functions. The macro does these steps:

1. It reads the graph topology.
2. If the graph has `trigger = reactor("name")`, it subscribes the graph to that reactor.
3. It checks the graph at compile time.
4. It generates a compiled async function.

### Full Syntax

```rust
#[cloacina_macros::reactor(
    name = "my_reactor",
    accumulators = [source1, source2],
    criteria = when_any(source1, source2),
)]
pub struct MyReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("my_reactor"),
    graph = {
        entry_node(source1, source2) -> next_node,
        next_node -> terminal_node,
    }
)]
pub mod my_graph {
    // Node functions here
}
```

The macro accepts only the fields `trigger` and `graph`. You must set `graph`. A field given two times is a compile error.

### `trigger` Attribute

The `trigger` attribute names the reactor that fires this graph. The string in `reactor("...")` must be the `name = "..."` of a `#[reactor]` declaration. The declaration can be in the crate, or in a dependency that the runtime registry loads.

| Syntax | Meaning |
|--------|---------|
| `trigger = reactor("my_reactor")` | The graph subscribes to the reactor named `my_reactor`. |
| no `trigger` | The graph is trigger-less. See [Trigger-less graphs](#trigger-less-graphs). |

The macro does not compare the graph with the reactor. The reconciler checks the binding at load time. The cache inputs of the entry nodes must be accumulators of the reactor.

### `graph` Attribute

The `graph` attribute declares the topology in a small language inside braces. Each line declares edges between nodes.

#### Linear Edges

```rust
graph = {
    entry(source_name) -> downstream_node,
    downstream_node -> terminal_node,
}
```

- `entry(source_name)`: the names in the parentheses are cache inputs from the `InputCache`.
- `->`: a linear edge. The output of the left node is an input of the right node.
- The macro finds the terminal nodes itself: a node with no outgoing edge is a terminal node.
- Each line must have `->` or `=>`. A bare node name is a compile error.

#### Routing Edges (Enum Dispatch)

```rust
graph = {
    decision(alpha, beta) => {
        Trade -> signal_handler,
        NoAction -> audit_logger,
    },
}
```

- `=>`: a routing edge. The node returns a Rust enum.
- Each `Variant -> target` sends one enum variant to one downstream node.
- The target node gets a reference to the inner data of the variant.
- Each routing branch can have its own terminal nodes.
- A routing edge with no variant is a compile error.

#### Fan-Out (One Node to Many)

```rust
graph = {
    compute(source) -> output_handler,
    compute(source) -> audit_logger,
}
```

A node can be the source of two or more edges. The node runs one time. Each downstream node gets a reference to the same output.

#### Fan-In (Many Nodes to One)

```rust
graph = {
    validate_a(a) -> merge,
    validate_b(b) -> merge,
}
```

Two or more nodes can feed the same downstream node. The downstream node gets each upstream output as a separate argument.

#### Diamond Graphs

```rust
graph = {
    entry(source) -> branch_a,
    entry(source) -> branch_b,
    branch_a -> merge,
    branch_b -> merge,
}
```

You can use fan-out and fan-in together. The macro sorts the nodes in topological order, so each node runs after its upstream nodes.

### Generated Function

The macro generates a compiled async function with the name `{module_name}_compiled`:

```rust
pub async fn my_graph_compiled(
    cache: &InputCache,
) -> GraphResult
```

This function runs all nodes in topological order. It returns the terminal outputs in `GraphResult::Completed { outputs, outputs_json, terminal_names }`. `outputs` holds the typed values. `outputs_json` holds a JSON copy of each value. If a terminal value does not serialize, its JSON copy is `null`.

`terminal_names` holds the name of the terminal node of each output, in the same order. A routing graph runs the terminal nodes of one branch only, so it gives fewer outputs than it has terminal nodes.

### Generated Registration

The macro emits an `inventory::submit!` entry of type `ComputationGraphEntry`. In an embedded build, `cloacina::Runtime::seed_from_inventory()` reads each entry at startup. It registers a constructor under the name of the graph module:

```rust
cloacina_workflow_plugin::inventory::submit! {
    cloacina_workflow_plugin::ComputationGraphEntry {
        name: "my_graph",
        constructor: || cloacina_computation_graph::ComputationGraphRegistration {
            graph_fn: std::sync::Arc::new(|cache| Box::pin(async move {
                my_graph_compiled(&cache).await
            })),
            trigger_reactor: Some("my_reactor".to_string()),
            accumulator_names: Vec::new(),
            reaction_mode: "when_any".to_string(),
        },
        graph_data_json: "...",   // the node and edge topology, as JSON
        input_interface: ...,     // one input slot for each cache source
    }
}
```

`trigger_reactor` names the reactor. The reconciler gets the accumulators and the mode from the reactor at load time.

The `inventory` entries replace the older `#[ctor]` path. No `ctor` dependency is necessary. See [Inventory and Runtime Seeding](../../explanation/engine/inventory-and-runtime-seeding/) for the reasons.

In a packaged build (`feature = "packaged"`), the macro emits the same entry. The [`cloacina_workflow_plugin::package!()`](../package-shell-macro/) shell reads it when the host calls the plugin. The constructor does not go into a `Runtime` of the process.

### Trigger-less graphs

A graph with no `trigger` is trigger-less. A workflow task invokes it directly with `#[task(invokes = computation_graph("name"))]`.

- The compiled function takes `context: &Context<Value>`, not an `InputCache`.
- An entry node gets the context as its first argument, for example `(ctx: &Context<Value>)`.
- A trigger-less graph cannot have cache inputs. A cache input in the topology is a compile error.
- Each terminal value must implement `Serialize`. The graph converts it to a `serde_json::Value`. If the conversion fails, the graph panics.
- The macro registers a `TriggerlessGraphEntry` with the names of the terminal nodes.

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

### Complete Example

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBookSnapshot { pub best_bid: f64, pub best_ask: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpreadSignal { pub spread: f64, pub mid_price: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormattedOutput { pub message: String }

#[cloacina_macros::reactor(
    name = "pricing_pipeline_reactor",
    accumulators = [orderbook],
    criteria = when_any(orderbook),
)]
pub struct PricingPipelineReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("pricing_pipeline_reactor"),
    graph = {
        ingest(orderbook) -> compute_spread,
        compute_spread -> format_output,
    }
)]
pub mod pricing_pipeline {
    use super::*;

    pub async fn ingest(orderbook: Option<&OrderBookSnapshot>) -> SpreadSignal {
        let book = orderbook.expect("orderbook should be present");
        SpreadSignal {
            spread: book.best_ask - book.best_bid,
            mid_price: (book.best_ask + book.best_bid) / 2.0,
        }
    }

    pub async fn compute_spread(input: &SpreadSignal) -> SpreadSignal {
        let spread_bps = (input.spread / input.mid_price) * 10_000.0;
        SpreadSignal { spread: spread_bps, mid_price: input.mid_price }
    }

    pub async fn format_output(input: &SpreadSignal) -> FormattedOutput {
        FormattedOutput {
            message: format!("Mid: {:.2}, Spread: {:.1} bps", input.mid_price, input.spread),
        }
    }
}

// Call the generated compiled function:
let mut cache = InputCache::new();
cache.update(SourceName::new("orderbook"), serialize(&my_book).unwrap());
let result = pricing_pipeline_compiled(&cache).await;
```

---

## Node Functions

Each `fn` item in a `#[computation_graph]` module is a node. Write each node as a `pub async fn`. The macro does these checks:

- Each node in the topology must have a function in the module.
- Each function in the module must be in the topology. Put helper functions outside the module.
- The module must have inline content (`mod name { ... }`, not `mod name;`).

### Entry Node Signature

An entry node reads directly from the `InputCache`. The topology declares the cache inputs as source names in parentheses. Each cache input becomes an `Option<&T>` parameter:

```rust
pub async fn entry_node(
    source_a: Option<&MyTypeA>,
    source_b: Option<&MyTypeB>,
) -> OutputType {
    // ...
}
```

The `Option` is `None` when the source has no data in the cache. When the cached bytes do not deserialize to `T`, the traversal ends with `GraphError::Deserialization`, which names the input, and no node runs. An entry node has no incoming edges from other nodes.

### Interior Node Signature

An interior node gets the output of each upstream node as a `&T` reference:

```rust
pub async fn process(input: &UpstreamOutput) -> MyOutput {
    // ...
}
```

If the node has cache inputs and upstream inputs, the cache inputs come first:

```rust
pub async fn enriched_process(
    config: Option<&ConfigData>,   // cache input
    input: &UpstreamOutput,        // from upstream node
) -> MyOutput {
    // ...
}
```

### Terminal Node Signature

A terminal node has the same signature as an interior node. The macro finds each node with no outgoing edges and marks it as a terminal node. The graph puts the return value into `GraphResult::Completed { outputs, .. }`:

```rust
pub async fn final_output(input: &ProcessedData) -> FinalResult {
    FinalResult { /* ... */ }
}
```

### Routing Node Signature

A routing node returns a Rust enum. Each variant holds data. The graph gives a reference to that data to the downstream node of the variant:

```rust
#[derive(Debug, Clone)]
pub enum DecisionOutcome {
    Trade(TradeSignal),
    NoAction(NoActionReason),
}

pub async fn decision(
    orderbook: Option<&OrderBookData>,
    pricing: Option<&PricingData>,
) -> DecisionOutcome {
    // Return the appropriate variant
}
```

### Blocking Nodes

Put `#[node(blocking)]` on a node to run it with `tokio::task::spawn_blocking`. Use it for CPU-heavy work. The async runtime has a small pool of worker threads. Synchronous CPU-heavy code on these threads blocks the other async tasks. `#[node(blocking)]` moves the node to the blocking thread pool. If a blocking node panics, the graph returns `GraphError::NodeExecution`.

```rust
#[node(blocking)]
pub async fn heavy_computation(input: &LargeDataSet) -> ProcessedResult {
    // CPU-bound work runs on the blocking thread pool
}
```

### Type Constraints

- A cache input type must implement `DeserializeOwned`. The cache keeps bincode bytes.
- A terminal type must be `Send + 'static`. If it implements `Serialize`, `outputs_json` holds its JSON copy.
- The compiled function returns a `Send` future. Thus each value that a node holds across an `.await` must be `Send`.

A routing enum does not need `Serialize` or `Deserialize`. It exists only in one run of the graph. The cache does not keep it.

---

## Core Types

### InputCache

The input cache holds the last serialized value of each accumulator source. The reactor updates it. The compiled graph function gets a snapshot.

```rust
use cloacina::computation_graph::types::InputCache;

let mut cache = InputCache::new();

// Update a source with serialized bytes
cache.update(SourceName::new("alpha"), serialize(&my_data).unwrap());

// Get and deserialize a cached value (returns Option<Result<T, GraphError>>)
let value: Option<Result<MyType, _>> = cache.get("alpha");

// Check if a source has data
let has_data: bool = cache.has("alpha");

// Get raw bytes without deserialization
let raw: Option<&[u8]> = cache.get_raw("alpha");

// Create an isolated snapshot (clone)
let snapshot: InputCache = cache.snapshot();

// Replace all entries with the entries of another cache
cache.replace_all(snapshot);

// Query size
let count: usize = cache.len();
let empty: bool = cache.is_empty();

// List all source names
let sources: Vec<&SourceName> = cache.sources();

// Read all entries: raw bytes, or each value as a JSON string
let raw_map = cache.entries_raw();
let json_map: HashMap<String, String> = cache.entries_as_json();
```

### SourceName

`SourceName` is the name of an accumulator source. It is the key of the `InputCache`.

```rust
use cloacina::computation_graph::types::SourceName;

let name = SourceName::new("orderbook");
let name_from_str: SourceName = "orderbook".into();
let name_from_string: SourceName = String::from("orderbook").into();
let s: &str = name.as_str();
```

### GraphResult

`GraphResult` is the return type of a compiled graph function.

```rust
use cloacina::computation_graph::types::GraphResult;

match result {
    GraphResult::Completed { outputs, outputs_json, terminal_names } => {
        // outputs: Vec<Box<dyn Any + Send>>
        // outputs_json: Vec<serde_json::Value>
        // terminal_names: Vec<String>, the terminal node of each output
        for output in &outputs {
            if let Some(val) = output.downcast_ref::<MyOutputType>() {
                // use val
            }
        }
    }
    GraphResult::Error(e) => {
        eprintln!("Graph failed: {}", e);
    }
}

// Constructors:
let ok = GraphResult::completed(vec![Box::new(42u32) as Box<dyn std::any::Any + Send>]);
let ok_json = GraphResult::completed_with_json(outputs, outputs_json);
let err = GraphResult::error(GraphError::MissingInput("alpha".to_string()));

// Predicates:
result.is_completed();
result.is_error();
```

`GraphResult::completed` sets `outputs_json` to an empty list.

### GraphError

These errors can occur when a graph runs.

| Variant | Meaning |
|---------|---------|
| `Serialization(String)` | A value did not serialize for the cache. |
| `Deserialization(String)` | Bytes from the cache did not deserialize. |
| `MissingInput(String)` | The cache has no entry for a required source. |
| `NodeExecution(String)` | A node function panicked or returned an error. |
| `Execution(String)` | The graph failed for another reason. |

### serialize / deserialize

The cache and the boundary wire use these helpers. The format is **bincode in all build profiles**. Debug builds and release builds use the same bytes, so producers and consumers of different profiles work together.

```rust
use cloacina::computation_graph::types::{serialize, deserialize};

// Serialize: bincode (all build profiles)
let bytes: Vec<u8> = serialize(&my_value)?;

// Deserialize: matches the serialize format
let value: MyType = deserialize(&bytes)?;
```

---

## Accumulator Types

An accumulator is a long-running process. It reads events from a source and sends serialized boundaries to the reactor.

### Accumulator Trait

This is the core trait for passthrough accumulators and event-processing accumulators:

```rust
#[async_trait::async_trait]
pub trait Accumulator: Send + 'static {
    /// The typed boundary produced for the reactor.
    type Output: Serialize + Send + 'static;

    /// Process raw event bytes and optionally produce a boundary.
    fn process(&mut self, event: Vec<u8>) -> Option<Self::Output>;

    /// Called on startup before the first receive.
    async fn init(&mut self, _ctx: &AccumulatorContext) -> Result<(), AccumulatorError> {
        Ok(())
    }
}
```

`process()` gets the raw bytes of each event. The implementation deserializes the bytes. Return `None` to send no boundary. Return `Some(output)` to send a boundary to the reactor. The runtime calls `process()` one event at a time.

### Passthrough Accumulator

A passthrough accumulator is the simplest type. It sends each event with no change, or with a small change:

```rust
struct PricingAccumulator;

#[async_trait::async_trait]
impl Accumulator for PricingAccumulator {
    type Output = PricingSignal;

    fn process(&mut self, event: Vec<u8>) -> Option<PricingSignal> {
        let update: PricingUpdate = serde_json::from_slice(&event).ok()?;
        Some(PricingSignal {
            price: update.mid_price,
            change_pct: 0.0,
        })
    }
}
```

#### `#[passthrough_accumulator]` Macro

This macro generates the struct and the trait implementation from a plain function:

```rust
#[cloacina_macros::passthrough_accumulator]
fn pricing(event: PricingUpdate) -> PricingSignal {
    PricingSignal { price: event.mid_price, change_pct: 0.0 }
}
// Generates: PricingAccumulator struct implementing Accumulator
```

The generated `process()` reads each event as JSON into the parameter type. If an event is not valid JSON for that type, the accumulator drops it.

All the accumulator macros emit an `AccumulatorEntry` in each build mode. The generated struct exists only in an embedded build. In a packaged build, the host gives the accumulator runtime.

### PollingAccumulator Trait

Use this trait for a pull source, for example a database or an API. A timer starts each poll:

```rust
#[async_trait::async_trait]
pub trait PollingAccumulator: Send + 'static {
    type Output: Serialize + DeserializeOwned + Send + 'static;

    /// Called on each timer tick. Return Some to emit, None to skip.
    async fn poll(&mut self) -> Option<Self::Output>;

    /// Polling interval.
    fn interval(&self) -> std::time::Duration;
}
```

#### `#[polling_accumulator]` Macro

```rust
#[cloacina_macros::polling_accumulator(interval = "5s")]
async fn check_config() -> Option<ConfigSnapshot> {
    // Query database or API
    Some(ConfigSnapshot { /* ... */ })
}
// Generates: CheckConfigAccumulator struct implementing PollingAccumulator
```

Always set `interval`. The function must return `Option<T>`. The interval suffixes are `ms` (milliseconds), `s` (seconds) and `m` (minutes).

### BatchAccumulator Trait

A batch accumulator keeps the events in a buffer. At each flush, it processes the buffer as one batch:

```rust
#[async_trait::async_trait]
pub trait BatchAccumulator: Send + 'static {
    type Output: Serialize + Send + 'static;

    /// Process a batch of raw event bytes. Called on flush.
    fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<Self::Output>;
}
```

The runtime never calls `process_batch` with an empty batch. These events start a flush:

- the timer of `flush_interval`
- a full buffer (`max_buffer_size`)
- a signal on the flush channel. The reactor sends this signal after each graph run, to each sender that `with_batch_flush_senders` gave it.
- shutdown, which drains the buffer

#### `#[batch_accumulator]` Macro

```rust
#[cloacina_macros::batch_accumulator(flush_interval = "10s", max_buffer_size = 100)]
fn aggregate_trades(events: Vec<TradeEvent>) -> Option<TradeSummary> {
    if events.is_empty() { return None; }
    Some(TradeSummary { count: events.len(), /* ... */ })
}
// Generates: AggregateTradesAccumulator struct implementing BatchAccumulator
```

Always set `flush_interval`. `max_buffer_size` is optional. The parameter must be `Vec<T>`, and the function must return `Option<T>`. The generated `process_batch` reads each event as JSON and drops each event that does not parse. The generated struct has a `config()` function that returns the `BatchAccumulatorConfig`.

### StreamAccumulator

Use a stream accumulator for a streaming source, for example Kafka.

#### `#[stream_accumulator]` Macro

```rust
#[cloacina_macros::stream_accumulator(type = "kafka", topic = "market.ticks", group = "pricing_group")]
fn market_tick(event: RawTick) -> PricingSignal {
    PricingSignal { price: event.price, change_pct: 0.0 }
}
// Generates: MarketTickAccumulator with stream backend config
```

Arguments:

| Argument | Required | Description |
|----------|----------|-------------|
| `type` | yes | The backend type, for example `"kafka"`. |
| `topic` | yes | The stream topic. |
| `group` | no | The consumer group. The default is `{fn_name}_group`. |
| `state` | no | A state type, with `Serialize` and `Deserialize`. With `state = T`, the function takes `(event, &mut T)`, and `new(initial_state)` makes the struct. The state is saved to the accumulator's checkpoint after each event and loaded at start. |

The generated `process()` reads each event as JSON. It drops each event that does not parse.

### StateAccumulator

A state accumulator keeps a bounded `VecDeque<T>` of past values. It saves the list through the data access layer (DAL) at each write, and it loads the list at startup. It sends the full list to the reactor as its boundary:

```rust
pub struct StateAccumulator<T> {
    buffer: VecDeque<T>,
    capacity: i32,
}
```

| `capacity` | Behavior |
|------------|----------|
| above 0 | Bounded. At the limit, the accumulator removes the oldest value. |
| below 0, for example -1 | Unbounded. |
| 0 | Write-only. The accumulator sends no history to the reactor. |

#### `#[state_accumulator]` Macro

```rust
#[cloacina_macros::state_accumulator(capacity = 10)]
pub fn previous_outputs() -> VecDeque<DecisionOutput> {
    VecDeque::new()
}
// Generates: PreviousOutputsStateAccumulator with create() and name() methods
```

Always set `capacity`. The function must have a body and must return `VecDeque<T>`.

### EventSource Trait

Use this trait for an accumulator that pulls events from an external source:

```rust
#[async_trait::async_trait]
pub trait EventSource: Send + 'static {
    async fn run(
        self,
        events: mpsc::Sender<Vec<u8>>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(), AccumulatorError>;
}
```

Use it with `accumulator_runtime_with_source()`. The event source runs on its own task, next to the processor. If `run` returns, the runtime shuts down.

---

## Reactor API

The `Reactor` type is the runtime engine that connects accumulators to a compiled graph. It applies the firing rule, keeps the input cache and calls the compiled graph function.

### Creation

```rust
use cloacina::computation_graph::reactor::{
    Reactor, ReactionCriteria, InputStrategy, CompiledGraphFn,
};
use tokio::sync::{mpsc, watch};

let (boundary_tx, boundary_rx) = mpsc::channel::<(SourceName, Vec<u8>)>(32);
let (_manual_tx, manual_rx) = mpsc::channel::<ManualCommand>(10);
let (shutdown_tx, shutdown_rx) = watch::channel(false);

let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
    Box::pin(async move { my_graph_compiled(&cache).await })
});

let reactor = Reactor::new(
    graph_fn,
    ReactionCriteria::WhenAny,
    InputStrategy::Latest,
    boundary_rx,
    manual_rx,
    shutdown_rx,
);
```

### Builder Methods

```rust
let reactor = Reactor::new(graph_fn, criteria, strategy, boundary_rx, manual_rx, shutdown_rx)
    .with_graph_name("market_maker".to_string())
    .with_expected_sources(vec![SourceName::new("alpha"), SourceName::new("beta")])
    .with_dal(dal)
    .with_health(health_tx)
    .with_accumulator_health(health_receivers)
    .with_batch_flush_senders(flush_senders);
```

| Method | Purpose |
|--------|---------|
| `with_graph_name(String)` | Sets the name that is the key of the saved cache in the DAL. |
| `with_expected_sources(Vec<SourceName>)` | Sets the sources that `WhenAll` waits for. Without it, `WhenAll` waits only for the sources it has seen. |
| `with_dal(DAL)` | Turns on cache persistence and crash recovery. |
| `with_tenant_id(Option<String>)` | Sets the tenant of the firings. |
| `with_health(watch::Sender<ReactorHealth>)` | Turns on health reports. |
| `with_accumulator_health(Vec<(String, watch::Receiver<AccumulatorHealth>)>)` | Turns on startup gating and the detection of degraded mode. |
| `with_batch_flush_senders(Vec<mpsc::Sender<()>>)` | Sends a flush signal to the batch accumulators after each run. |
| `with_evaluator(Arc<dyn ReactorFireDecider>)` | Replaces the `WhenAny` / `WhenAll` rule with a firing hook, for example a WASM reactor constructor, under both input strategies. Under `Sequential` the hook decides after each queued boundary. |
| `with_graph_executor(Arc<dyn GraphExecutor>)` | Sets where the firings run. The default is in process. |

### Running the Reactor

```rust
// Get a handle before running (for WebSocket queries)
let handle = reactor.handle();

// Run (consumes the reactor, returns at shutdown)
tokio::spawn(reactor.run());
```

### ReactorHandle

`ReactorHandle` gives shared access to the state of the reactor:

```rust
let state: HashMap<String, String> = handle.get_state().await;
let (fires, last_fire_unix_ms): (u64, Option<i64>) = handle.stats();
let paused: bool = handle.is_paused();
handle.pause();
handle.resume();
```

A paused reactor does not run the graph. It continues to accept boundaries.

### InputStrategy

| Strategy | Behavior |
|----------|----------|
| `InputStrategy::Latest` | One slot for each source. Each update replaces the slot. The graph always runs with the newest data. |
| `InputStrategy::Sequential` | The reactor keeps the boundaries in order and applies them to the cache one at a time. The graph runs after each boundary that meets the reaction criteria (or for which the evaluator says to fire): with `WhenAny`, one time for each queued boundary. |

### ReactionCriteria

`ReactionCriteria` is a re-export of `cloacina_computation_graph::ReactionMode`.

| Criteria | Behavior |
|----------|----------|
| `ReactionCriteria::WhenAny` | The reactor fires when one or more sources have new data. |
| `ReactionCriteria::WhenAll` | The reactor fires only when all expected sources have new data. |

### ManualCommand

Send these commands to the reactor from outside:

```rust
use cloacina::computation_graph::reactor::ManualCommand;

// Fire with current cache state
manual_tx.send(ManualCommand::ForceFire).await;

// Fire with injected state (replaces cache)
manual_tx.send(ManualCommand::FireWith(custom_cache)).await;
```

### Reactor Health States

The reactor reports its health on a `watch` channel:

| State | Meaning |
|-------|---------|
| `Starting` | The reactor loads the cache from the DAL and starts the accumulators. |
| `Warming { healthy, waiting }` | Some accumulators are healthy. The reactor waits for the others. |
| `Live` | All accumulators are healthy. The reactor applies the firing rule. |
| `Degraded { disconnected }` | The reactor was live, and an accumulator disconnected. The reactor runs with old data. |

### Channel Architecture

```text
                    socket_tx
External Events ──────────────→ Accumulator ──→ BoundarySender
                                                      │
                    boundary_tx                        │
                  <-------------------------------------+
                  │
                  ▼
              Reactor (boundary_rx)
                  │
                  ├── Receiver task: updates InputCache, sets dirty flags
                  ├── Strategy: evaluates WhenAny/WhenAll criteria
                  └── Executor: calls compiled graph function

ManualCommand ──→ manual_rx ──→ Reactor (ForceFire / FireWith)
```

### Accumulator Runtime

This example starts an accumulator with the full runtime: a socket receiver, a merge channel and a processor.

```rust
let (boundary_tx, boundary_rx) = mpsc::channel(32);
let (socket_tx, socket_rx) = mpsc::channel(10);
let (shutdown_tx, shutdown_rx) = shutdown_signal();

let sender = BoundarySender::new(boundary_tx, SourceName::new("pricing"));
let ctx = AccumulatorContext {
    output: sender,
    name: "pricing".to_string(),
    shutdown: shutdown_rx,
    checkpoint: None,
    health: None,
};

tokio::spawn(accumulator_runtime(
    MyAccumulator, ctx, socket_rx, AccumulatorRuntimeConfig::default(),
));

// Push events through the socket channel. MyAccumulator reads them as JSON.
socket_tx.send(serde_json::to_vec(&my_event).unwrap()).await.unwrap();
```

`AccumulatorRuntimeConfig::default()` sets `merge_channel_capacity` to 1024.

---

## Runtime registration

The `inventory` entries drive the registration. Each `#[reactor]` macro emits a `ReactorEntry`. Each `#[computation_graph]` macro emits a `ComputationGraphEntry`. See [Generated Registration](#generated-registration) above.

At startup, the runtime registers each reactor and each graph by name from those entries:

- In an embedded build, `Runtime::seed_from_inventory()` reads the entries.
- In a packaged build, `cloacina_workflow_plugin::package!()` reads them when the host loads the library.

The macros are sufficient. You do not call a registration function.

---

## Packaging (for .cloacina packages)

You can compile computation graphs into `.cloacina` packages. The server loads a package with no new build of the server.

### Package Cargo.toml

A graph package needs no `[lib] crate-type`, no `[features]` table and no `build.rs`. The compiler adds the `cdylib` and `rlib` crate types and the `packaged` feature when it builds the package. The generated code uses `cloacina_computation_graph` paths, so the package must depend on that crate:

```toml
[package]
name = "my-market-maker"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-computation-graph = "0.12"
cloacina-macros = "0.12"
cloacina-workflow = { version = "0.12", features = ["packaged"] }
cloacina-workflow-plugin = "0.12"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

Call the shell macro at the crate root of `src/lib.rs`, with no `cfg` gate:

```rust
cloacina_workflow_plugin::package!();
```

### FFI Exports

The [`cloacina_workflow_plugin::package!()`](../package-shell-macro/) shell macro exposes the graph to the fidius plugin system. Each `#[computation_graph]` does **not** emit its own `_ffi` module now. The one `package!()` call emits one `CloacinaPlugin` implementation for the whole crate. Its foreign function interface (FFI) vtable has these graph methods:

| Method | Purpose |
|--------|---------|
| `get_graph_metadata()` | Returns the graph name, the reaction mode and the accumulator declarations. |
| `execute_graph(request)` | Makes an `InputCache` from the request, runs the compiled graph and returns the results. |

The [FFI Vtable Reference](../ffi-vtable/) gives all the methods.

### Graph Metadata in package.toml

A graph package has a `package.toml`. The graph settings are in the `[metadata]` table:

```toml
[package]
name = "my-market-maker"
version = "0.1.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "rust"
graph_name = "market_maker"
description = "Market-maker computation graph"
reaction_mode = "when_any"
input_strategy = "latest"
```

- `reaction_mode` is `"when_any"` or `"when_all"`.
- `input_strategy` is `"latest"` or `"sequential"`. The reconciler applies it when it loads the graph.
- `[[metadata.accumulators]]` entries change the type and the config of an accumulator, by name. The reconciler merges them with the declarations of the package.
- For a Python package, `graph_name` with `entry_module` marks a computation-graph package. A Rust package declares its graph through `get_graph_metadata()`.

The parser of the manifest uses `deny_unknown_fields`. Thus it refuses an old `[package] type = "computation_graph"` field, and old `[graph]` or `[[graph.accumulators]]` tables. Declare the accumulator sources in the `#[reactor]` macro.

### How the Reconciler Loads Packaged Graphs

1. The reconciler loads a `.cloacina` package.
2. If `get_graph_metadata()` returns graph metadata, the reconciler merges the `[[metadata.accumulators]]` overrides into it.
3. `build_declaration_from_ffi()` loads the library through fidius and makes a `ComputationGraphDeclaration`.
4. The `ComputationGraphScheduler` starts the accumulators and the reactor from the declaration.
5. At each fire of the reactor, the host calls `execute_graph()` on the loaded plugin.
6. The plugin reads the cache, runs the compiled graph and returns the terminal outputs.

The FFI boundary always uses JSON strings, in all build profiles. In the plugin, the cache uses the native wire format of the graph, which is bincode in all build profiles.

---

## Topology Validation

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

---

## Routing Example (Complete)

This example is a market-maker decision engine with enum dispatch:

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

The macro generates a `match` on the enum. Each arm gives the variant data to its downstream node. Each arm runs its target node and adds the result to the terminal outputs.
