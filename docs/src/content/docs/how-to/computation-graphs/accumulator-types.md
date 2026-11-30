---
title: "Choosing and Using Accumulator Types"
description: "How to select and configure the right accumulator type for your computation graph"
sidebar:
  order: 20
---

This guide describes the five accumulator types of a computation graph. It tells you when to use each type and how to write it.

## Prerequisites

- You know the concepts of a computation graph (see the [computation graphs tutorial series](../../../tutorials/embed/)).
- You have a computation graph that you declare with `#[cloacina_macros::computation_graph]`.

## What Is an Accumulator?

An accumulator sits between an external data source and a reactor. It receives raw events, changes them into typed boundaries, and sends the boundaries to the reactor of your graph. Each accumulator type has a socket channel for external pushes.

## Decision Matrix

| Type | Source | Emission pattern | Use when |
|------|--------|-----------------|----------|
| Passthrough | External push (socket only) | One in, one out | You have no broker and want the lowest overhead |
| Stream | Message broker (Kafka, and others) | Broker and socket | You read a continuous, high-volume feed from a topic |
| Polling | Timer | Periodic | You pull from a source, for example a database or a REST API |
| Batch | Socket buffer | Timer, size or reactor signal | You collect the events that arrive between two traversals |
| State | Socket and a bounded history buffer, persisted to the DAL | Keeps the last *N* boundaries | A cyclic graph reads its own recent outputs back as input |

---

## Passthrough

`#[passthrough_accumulator]` changes each event when it arrives and emits one boundary for each event. It has no event loop of its own: all events come in through the socket channel. The runtime reports the health state `SocketOnly` at startup.

### Function signature

```rust
fn my_accumulator(event: InputType) -> OutputType { ... }
```

### Example

```rust
use cloacina_macros::passthrough_accumulator;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawPrice {
    pub symbol: String,
    pub price: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedPrice {
    pub symbol: String,
    pub price_cents: i64,
}

#[passthrough_accumulator]
fn normalize_price(event: RawPrice) -> NormalizedPrice {
    NormalizedPrice {
        symbol: event.symbol,
        price_cents: (event.price * 100.0).round() as i64,
    }
}
```

The macro generates the unit struct `NormalizePriceAccumulator`, which implements the `Accumulator` trait. Run it with `accumulator_runtime`:

```rust
use cloacina::computation_graph::accumulator::{
    accumulator_runtime, AccumulatorContext, AccumulatorRuntimeConfig,
};

let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(64);

let ctx = AccumulatorContext {
    output: boundary_sender,
    name: "normalize_price".to_string(),
    shutdown: shutdown_rx.clone(),
    checkpoint: None,
    health: None,
};

tokio::spawn(accumulator_runtime(
    NormalizePriceAccumulator,
    ctx,
    socket_rx,
    AccumulatorRuntimeConfig::default(),
));

// Push events through the socket channel as JSON bytes.
let event = RawPrice { symbol: "BTC".into(), price: 42000.50 };
socket_tx.send(serde_json::to_vec(&event).unwrap()).await.unwrap();
```

The generated accumulator reads each socket event as JSON. It drops an event that is not valid JSON for the input type.

---

## Stream

`#[stream_accumulator(type = "...", topic = "...")]` connects a message broker backend to the accumulator runtime. Events come from the broker and from the socket channel. The health state goes from `Starting` to `Connecting`. It changes to `Live` when the runtime starts the source task.

### Arguments

| Argument | Type | Description |
|----------|------|-------------|
| `type` | string (required) | Backend type, for example `"kafka"` |
| `topic` | string (required) | The topic or queue to consume |
| `group` | string (optional) | Consumer group. The default is `"{fn_name}_group"` |
| `state` | Rust type (optional) | Mutable state that the function keeps across events |

### Stateless example

```rust
use cloacina_macros::stream_accumulator;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderEvent {
    pub order_id: String,
    pub quantity: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderSummary {
    pub order_id: String,
    pub quantity: u32,
}

#[stream_accumulator(type = "kafka", topic = "orders")]
fn process_order(event: OrderEvent) -> OrderSummary {
    OrderSummary {
        order_id: event.order_id,
        quantity: event.quantity,
    }
}
```

The macro generates `ProcessOrderAccumulator` with `new()` and a `Default` implementation.

### Stateful example: a running total

Add `state = Type` to keep mutable state across events. The function receives `&mut State` as its second argument.

```rust
use cloacina_macros::stream_accumulator;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaleEvent {
    pub amount: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunningTotal {
    pub total: f64,
    pub count: u64,
}

#[stream_accumulator(type = "kafka", topic = "sales", state = RunningTotal)]
fn accumulate_sales(event: SaleEvent, state: &mut RunningTotal) -> RunningTotal {
    state.total += event.amount;
    state.count += 1;
    state.clone()
}
```

The macro generates `AccumulateSalesAccumulator` with `new(initial_state: RunningTotal)`:

```rust
let acc = AccumulateSalesAccumulator::new(RunningTotal::default());
```

The state type must implement `Serialize` and `Deserialize`. When the accumulator has a checkpoint (the graph scheduler has a DAL), the runtime saves the state after each event. It loads the state when the accumulator starts, so the state survives a restart. With no saved state, the accumulator starts from the state given to `new`.

Use a stateful accumulator when you must keep memory across events, for example a window, a total or a deduplication table.

---

## Polling

`#[polling_accumulator(interval = "...")]` calls an async function on a fixed timer. It emits a boundary when the function returns `Some`. Use it for a source that you pull from, for example a REST API, a database or a configuration service.

### Function signature

The function must be async and return `Option<OutputType>`. Return `None` when the source has no change since the last poll.

```rust
async fn my_poller() -> Option<OutputType> { ... }
```

### Interval format

The interval accepts the suffixes `ms`, `s` and `m`: `"100ms"`, `"5s"`, `"1m"`.

### Example: poll a REST API

```rust
use cloacina_macros::polling_accumulator;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeRate {
    pub base: String,
    pub rate: f64,
}

#[polling_accumulator(interval = "30s")]
async fn fetch_exchange_rate() -> Option<ExchangeRate> {
    // In production, make an HTTP request here.
    // Return None if the rate has no change.
    Some(ExchangeRate {
        base: "USD".to_string(),
        rate: 1.08,
    })
}
```

The macro generates the unit struct `FetchExchangeRateAccumulator`. Run it with `polling_accumulator_runtime`:

```rust
use cloacina::computation_graph::accumulator::{
    polling_accumulator_runtime, AccumulatorContext,
};

let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(16);

let ctx = AccumulatorContext {
    output: boundary_sender,
    name: "fetch_exchange_rate".to_string(),
    shutdown: shutdown_rx.clone(),
    checkpoint: None,
    health: None,
};

tokio::spawn(polling_accumulator_runtime(
    FetchExchangeRateAccumulator,
    ctx,
    socket_rx,
));
```

The first poll occurs after one full interval, not at startup. One poll runs at a time: the runtime skips an interval that passes while a poll runs. If `checkpoint` holds a handle, the runtime saves the last successful poll result to the DAL. After a restart, the runtime emits that saved value immediately. Then it waits one interval for new data.

---

## Batch

`#[batch_accumulator(flush_interval = "...")]` keeps the socket events in a buffer. It flushes them as a `Vec<Event>` on one of three triggers: a timer, a maximum buffer size, or a signal from the reactor after a traversal. Use it to collect all events between two traversals and process them as one unit.

### Arguments

| Argument | Type | Description |
|----------|------|-------------|
| `flush_interval` | string (required) | The interval of the timer flush |
| `max_buffer_size` | integer (optional) | The runtime also flushes when the buffer reaches this size |

### Function signature

```rust
fn my_batcher(events: Vec<EventType>) -> Option<OutputType> { ... }
```

Return `None` to emit no boundary for a batch. The runtime does not call the function for an empty buffer. The generated accumulator drops an event that is not valid JSON for the event type.

### Example: an audit log aggregator

```rust
use cloacina_macros::batch_accumulator;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub user_id: String,
    pub action: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditBatch {
    pub events: Vec<AuditEvent>,
    pub event_count: usize,
}

#[batch_accumulator(flush_interval = "1s", max_buffer_size = 500)]
fn aggregate_audit(events: Vec<AuditEvent>) -> Option<AuditBatch> {
    if events.is_empty() {
        return None;
    }
    let count = events.len();
    Some(AuditBatch { events, event_count: count })
}
```

The macro generates the unit struct `AggregateAuditAccumulator`. Its function `AggregateAuditAccumulator::config()` returns a `BatchAccumulatorConfig` with the values of the macro arguments. Run it with `batch_accumulator_runtime`:

```rust
use cloacina::computation_graph::accumulator::{
    batch_accumulator_runtime, flush_signal, AccumulatorContext, BatchAccumulatorConfig,
};
use std::time::Duration;

// Create the flush signal. The reactor holds the sender end.
let (flush_tx, flush_rx) = flush_signal();

let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(256);

let ctx = AccumulatorContext {
    output: boundary_sender,
    name: "aggregate_audit".to_string(),
    shutdown: shutdown_rx.clone(),
    checkpoint: None,
    health: None,
};

let config = BatchAccumulatorConfig {
    flush_interval: Some(Duration::from_secs(1)),
    max_buffer_size: Some(500),
};

tokio::spawn(batch_accumulator_runtime(
    AggregateAuditAccumulator,
    ctx,
    socket_rx,
    flush_rx,
    config,
));

// Give flush_tx to Reactor::with_batch_flush_senders. Then the reactor
// sends a flush after each traversal.
```

The reactor sends a signal on the flush sender after each successful traversal. The timer and the size limit are fallbacks. At shutdown, the runtime flushes the events that stay in the buffer.

---

## State

`#[state_accumulator(capacity = N)]` keeps a bounded history buffer of the most
recent `N` boundaries. It persists the buffer to the DAL, so the history stays
after a restart. It gets its values from the socket and has no external source.
Use it for a cyclic graph that reads its own recent outputs back as input.

### Function signature

The function takes no argument and returns the history type as a
`VecDeque<T>`. The macro uses only the signature and manages the buffer:

```rust
use cloacina_macros::state_accumulator;
use std::collections::VecDeque;

#[state_accumulator(capacity = 10)]
fn previous_outputs() -> VecDeque<DecisionOutput> {
    VecDeque::new()
}
```

The macro generates `PreviousOutputsStateAccumulator`. Its function `create()` returns a `StateAccumulator<DecisionOutput>`; run that with `state_accumulator_runtime`.

The buffer keeps the last `capacity` entries. When a new boundary arrives, it removes the oldest entry. The capacity is a signed integer:

- A positive value sets the size of the window.
- A negative value (for example `-1`) makes the buffer unbounded.
- `0` makes the accumulator a write-only sink that emits no history back.

The runtime reports the health state `SocketOnly`. A graph that restarts gets its earlier history back from the DAL. See the
[Computation Graphs reference](../../../reference/computation-graphs/)
for the generated runtime details.

---

## Health states

Each accumulator type reports health through a `watch::Receiver<AccumulatorHealth>`. The states are:

| State | Meaning |
|-------|---------|
| `Starting` | The runtime loads the checkpoint from the DAL |
| `Connecting` | The checkpoint is loaded and the source task starts (stream only) |
| `Live` | The accumulator processes events and pushes boundaries |
| `Disconnected` | The accumulator lost the broker connection and tries again (stream only) |
| `SocketOnly` | The accumulator has no source of its own and is healthy (passthrough, state) |

To enable the reports, give a health sender in `AccumulatorContext::health`. The reactor uses these receivers to gate its own startup and to find degraded mode.

## In a package on a server

In a package, the server builds each accumulator from its type and its config. The `[[metadata.accumulators]]` entry wins over the macro. The server does not call the body of a function under an accumulator macro or decorator. A server without single trust runs no tenant code in its process ([security model](../../../explanation/service/security-model/#tenant-code-and-the-server-process)). So it accepts these types:

| Type | Rust package | Python package |
|---|---|---|
| `passthrough`, `batch`, `state` | loads | loads |
| `stream` | loads, unless its `provider` is native | refused |
| `polling` | refused: a package carries no poll code | loads; the poll function runs on an agent of the tenant |

The graph of a package that loads runs on an agent of the tenant at each firing. The server gives a refused package the `build_status` `failed`, and the `build_error` names the accumulators. With `--single-trust`, in embedded use and in the daemon, the server refuses no type.

For a Python `polling` accumulator, the server keeps the timer, the last-output checkpoint and the send to the reactor. At each interval, the server sends the poll to an agent of the tenant. The agent calls the poll function and answers with its value or with no change ([polling accumulators on agents](../../../explanation/service/execution-agent-fleet/#polling-accumulators-on-agents)). So on a server:

- Each poll is one dispatch and needs a live agent of the tenant. A poll with no answer emits nothing for that interval.
- One poll runs at a time. The server skips an interval that passes while a poll is out.
- The module globals of the poll function last only as long as the worker process of the agent that runs the polls. Keep durable state outside the process.

### Input strategy

The `input_strategy` of `[metadata]` in `package.toml` sets the strategy of the graph of the package. The values are `latest` and `sequential`; the default is `latest`. The reactor of the same package that the graph binds to also uses this strategy.

The rule is the same for a Rust package and a Python package. It is also the same for a load in process (single trust, embedded use, the daemon) and for a load from the stored document. The document that the compiler stores gives the same strategy.

A reactor of another package keeps the strategy that it loaded with. If a graph binds to that reactor with a different strategy, the graph does not load. The package load fails, and its error names the graph, the reactor and `input strategy differs`. To fix it, give the graph the strategy of the reactor in `package.toml`.

```toml
[metadata]
graph_name = "orders_graph"
input_strategy = "sequential"
```

## Related

- [Computation graphs tutorial 12: a full multi-source graph](../../../tutorials/embed/12-full-pipeline/)
- [How to monitor computation graph health](../computation-graph-health/)
- [How to use when_all reaction criteria](../when-all-criteria/)
