---
title: "Choosing and Using Accumulator Types"
description: "How to select and configure the right accumulator type for your computation graph"
sidebar:
  order: 20
---

This guide tells you when to use each of the five accumulator types and how to write it. An accumulator receives raw events, changes them into typed boundaries, and sends the boundaries to the reactor of your graph. Each accumulator type has a socket channel for external pushes.

## Decision Matrix

| Type | Source | Emission pattern | Use when |
|------|--------|-----------------|----------|
| Passthrough | External push (socket only) | One in, one out | You have no broker and want the lowest overhead |
| Stream | Message broker (Kafka, and others) | Broker and socket | You read a continuous, high-volume feed from a topic |
| Polling | Timer | Periodic | You pull from a source, for example a database or a REST API |
| Batch | Socket buffer | Timer, size or reactor signal | You collect the events that arrive between two traversals |
| State | Socket and a bounded history buffer, persisted to the DAL | Keeps the last *N* boundaries | A cyclic graph reads its own recent outputs back as input |

The wiring of an accumulator to a reactor (`AccumulatorContext`, the runtime task, the socket channel) is in [tutorial 11](../../../tutorials/embed/11-accumulators/) and the [Computation Graphs reference](../../../reference/computation-graphs/). Each accumulator reports a health state. The states are in [Monitoring computation graph health](../computation-graph-health/#accumulator-health-states).

## Passthrough

`#[passthrough_accumulator]` changes each event when it arrives and emits one boundary for each event. It has no event loop of its own: all events come in through the socket channel. The runtime reports the health state `SocketOnly` at startup.

The input and output types derive `Serialize` and `Deserialize`:

```rust
use cloacina_macros::passthrough_accumulator;

#[passthrough_accumulator]
fn normalize_price(event: RawPrice) -> NormalizedPrice {
    NormalizedPrice {
        symbol: event.symbol,
        price_cents: (event.price * 100.0).round() as i64,
    }
}
```

The macro generates the unit struct `NormalizePriceAccumulator`, which implements the `Accumulator` trait. Run it with `accumulator_runtime`. The generated accumulator reads each socket event as JSON. It drops an event that is not valid JSON for the input type.

## Stream

`#[stream_accumulator(type = "...", topic = "...")]` connects a message broker backend to the accumulator runtime. Events come from the broker and from the socket channel. The health state goes from `Starting` to `Connecting`. It changes to `Live` when the runtime starts the source task.

| Argument | Type | Description |
|----------|------|-------------|
| `type` | string (required) | Backend type, for example `"kafka"` |
| `topic` | string (required) | The topic or queue to consume |
| `group` | string (optional) | Consumer group. The default is `"{fn_name}_group"` |
| `state` | Rust type (optional) | Mutable state that the function keeps across events |

With `state = Type`, the function receives `&mut State` as its second argument:

```rust
use cloacina_macros::stream_accumulator;

#[stream_accumulator(type = "kafka", topic = "sales", state = RunningTotal)]
fn accumulate_sales(event: SaleEvent, state: &mut RunningTotal) -> RunningTotal {
    state.total += event.amount;
    state.count += 1;
    state.clone()
}
```

The macro generates `AccumulateSalesAccumulator` with `new(initial_state: RunningTotal)`. Without `state`, it generates `new()` and a `Default` implementation.

The state type must implement `Serialize` and `Deserialize`. When the accumulator has a checkpoint (the graph scheduler has a DAL), the runtime saves the state after each event and loads it at start. With no saved state, the accumulator starts from the state given to `new`.

## Polling

`#[polling_accumulator(interval = "...")]` calls an async function on a fixed timer. The function must be async and return `Option<OutputType>`. It emits a boundary for `Some`. Return `None` when the source has no change since the last poll. The interval accepts the suffixes `ms`, `s` and `m`: `"100ms"`, `"5s"`, `"1m"`.

```rust
use cloacina_macros::polling_accumulator;

#[polling_accumulator(interval = "30s")]
async fn fetch_exchange_rate() -> Option<ExchangeRate> {
    // Make the HTTP request here. Return None if the rate has no change.
    Some(ExchangeRate { base: "USD".to_string(), rate: 1.08 })
}
```

The macro generates the unit struct `FetchExchangeRateAccumulator`. Run it with `polling_accumulator_runtime`.

The first poll occurs after one full interval, not at startup. One poll runs at a time: the runtime skips an interval that passes while a poll runs. If `checkpoint` holds a handle, the runtime saves the last successful poll result to the DAL. After a restart, the runtime emits that saved value immediately. Then it waits one interval for new data.

### Polling in a package

A polling accumulator works in three places:

- **Embedded:** your program runs the generated struct with `polling_accumulator_runtime`.
- **In a package on a daemon or on a server with `--single-trust`:** the host opens the package library. It calls the poll function on the interval.
- **In a package on a server without single trust:** the worker of the reactor calls the poll function on an agent of the tenant. The server does not open the library.

In a package, the host calls the function through the plugin interface of the package (the method `invoke_accumulator_poll`). The value goes to the host as JSON, so the output type must implement `Serialize`. 
A polling accumulator in a package must have a poll function. The host finds the function when it loads the reactor. If it finds none, the reactor does not load, and the error names the package, the reactor and the accumulator. The host finds no poll function in these conditions:

- The package is from a build before the method `invoke_accumulator_poll`. Build the package again.
- A `[[metadata.accumulators]]` entry sets `type = "polling"` for an accumulator that has no `#[polling_accumulator]` function (Rust) or no `@cloaca.polling_accumulator` function (Python) of that name. Correct the entry, or write the function.

The error shows in the log of the process that loads the reactor: the worker's agent, the daemon, or the server with `--single-trust`. A daemon or a server with `--single-trust` also refuses the package.

One poll of a packaged accumulator has a time limit. The default is 60 seconds. Set a different limit with `timeout`:

```rust
#[polling_accumulator(interval = "30s", timeout = "10s")]
async fn fetch_exchange_rate() -> Option<ExchangeRate> {
    // ...
}
```

A poll that panics emits nothing. A poll that passes its time limit also emits nothing: the package stops the poll at its next `.await`. The host writes a warning for each. The reactor and the other accumulators continue, and the next interval polls again. If a poll blocks its thread and does not return, the host polls nothing for that accumulator until the poll returns.

`timeout` has no effect in embedded use: there your program calls the function directly.

A packaged accumulator of this type keeps its last value in the checkpoint of its reactor, the same as a Python one. On an agent, the worker that starts after a failover emits that value. Then it polls on the interval.

## Batch

`#[batch_accumulator(flush_interval = "...")]` keeps the socket events in a buffer and flushes them as a `Vec<Event>`. A flush occurs on the `flush_interval` timer or at the optional `max_buffer_size`. Return `None` to emit no boundary for a batch. The runtime does not call the function for an empty buffer. The generated accumulator drops an event that is not valid JSON for the event type.

```rust
use cloacina_macros::batch_accumulator;

#[batch_accumulator(flush_interval = "1s", max_buffer_size = 500)]
fn aggregate_audit(events: Vec<AuditEvent>) -> Option<AuditBatch> {
    Some(AuditBatch { events })
}
```

The macro generates the unit struct `AggregateAuditAccumulator`. Its function `config()` returns a `BatchAccumulatorConfig` with the values of the macro arguments. Run it with `batch_accumulator_runtime`. Create the flush channel with `flush_signal()` and give the receiver to the runtime. A send on the channel flushes the buffer at once.

#### A restart with events in the buffer

With a handle in `checkpoint`, the runtime saves each event of the buffer. A packaged graph on a server always has one. What you can rely on:

| The process ends | `sequential` | `latest` |
|---|---|---|
| By a stop or an unload | Each event runs one time. The events in the buffer stay in the store, and the next start takes them. | The same. A newer batch replaces a batch that waits for its run. |
| By a kill | Each event runs at least one time. | Each event of the newest batch runs at least one time. A newer batch replaces a batch whose run did not end. |

- After a kill, a batch can run again. This occurs when the kill comes before the reactor saves the end of the run. Make the graph safe to run two times on the same event.
- The events that run again can be in a different batch. Do not use the content of a batch as its identity.
- A batch whose run failed does not run again.
- When the reactor does not save its state in 2 seconds at a stop, a batch can run again after the stop too.
- On an agent, a restart goes on from the last stored checkpoint. A `latest` reactor then fires one time with the values that it restored.

With no handle in `checkpoint`, the runtime flushes the buffer at shutdown, and a kill loses the events in it.

## State

`#[state_accumulator(capacity = N)]` keeps a bounded history buffer of the most recent `N` boundaries. It persists the buffer to the DAL, so the history stays after a restart. It gets its values from the socket and has no external source.

The function takes no argument and returns the history type as a `VecDeque<T>`. The macro uses only the signature and manages the buffer:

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

The runtime reports the health state `SocketOnly`. A graph that restarts gets its earlier history back from the DAL.

## In a package on a server

In a package, each accumulator comes from its type and its config. The `[[metadata.accumulators]]` entry wins over the macro. A server without single trust runs no tenant code in its process ([security model](../../../explanation/service/security-model/#tenant-code-and-the-server-process)). The reactor of a package, its accumulators and its graph run in one worker process on an agent of the tenant. So the server loads each type:

| Type | Rust package | Python package |
|---|---|---|
| `passthrough`, `batch`, `state` | loads | loads |
| `stream` | loads, with a WASM or a native `provider` | loads |
| `polling` | loads; the poll function runs in the worker of its reactor | loads; the poll function runs in the worker of its reactor |

The server gives a package with a type that is not in this table the `build_status` `failed`, and the `build_error` names the accumulator.

A reactor needs a live agent of its tenant. A `{{ VAR }}` in an accumulator's config resolves in the worker, so set `CLOACINA_VAR_<NAME>` in the agent's environment. With `--single-trust` the reactor runs in the server process, and the variable resolves from the server's environment.

A value into an accumulator, and a value an accumulator emits, has a size limit (8 KiB by default). The limit applies on an agent, on a server with `--single-trust` and in embedded use. A `state` accumulator emits its whole window as one value, so keep the window under the limit. The owner, the checkpoints and the limits are in [Reactors on agents](../../../explanation/service/execution-agent-fleet/#reactors-on-agents).

### Input strategy

The `input_strategy` of `[metadata]` in `package.toml` sets the strategy of the graph of the package. The values are `latest` and `sequential`; the default is `latest`. The reactor of the same package that the graph binds to also uses this strategy.

The rule is the same for Rust and Python packages, and for each load path. A reactor of another package keeps the strategy that it loaded with. If a graph binds to that reactor with a different strategy, the graph does not load. The package load fails, and its error names the graph, the reactor and `input strategy differs`. To fix it, give the graph the strategy of the reactor in `package.toml`.

```toml
[metadata]
graph_name = "orders_graph"
input_strategy = "sequential"
```

