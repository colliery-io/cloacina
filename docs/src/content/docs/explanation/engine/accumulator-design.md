---
title: "Accumulator Design"
description: "Why there are five accumulator types, how an accumulator runs, what each one saves, and what accumulators leave to other systems"
sidebar:
  order: 20
---

An accumulator is the edge between the outside world and a computation graph. It
is a long-lived Tokio task that reads a source, turns raw events into typed
boundaries, and sends them to the reactor. This page explains the five types, how
an accumulator runs, and what it saves.

## Why five types

Data reaches a graph in different ways. Some comes from a broker that can replay
it. Some must be polled. Some is pushed by another process. Some means nothing
until it is aggregated. Some is the graph's own output, fed back as a window.

One abstraction for all of these would be large and leaky. Each of the five
types (passthrough, stream, polling, batch, state) covers one way in, so each
accumulator stays small and the hard part stays where it belongs: in the broker,
the poll interval, or the aggregation code.

## The trait

The event-driven types implement `cloacina::computation_graph::Accumulator`:

```rust
pub trait Accumulator: Send + 'static {
    type Output: Serialize + Send + 'static;

    /// Turn raw event bytes into a boundary, or into nothing.
    fn process(&mut self, event: Vec<u8>) -> Option<Self::Output>;

    /// Called once at start, before the first event.
    async fn init(&mut self, _ctx: &AccumulatorContext) -> Result<(), AccumulatorError> {
        Ok(())
    }
}
```

`process()` gets raw bytes. The implementor owns deserialization, so the
runtime does not depend on a format. `Some(boundary)` goes to the reactor;
`None` drops the event. One processor task calls `process()` for each event in
turn, so `&mut self` needs no lock. The accumulator macros
(`#[passthrough_accumulator]`, `#[stream_accumulator]` and the others) write this
impl, including a JSON deserialize step, from a typed function.

`init()` is where an accumulator restores saved state.

## How an accumulator runs

```text
socket only (passthrough):

  [socket task] ──mpsc──▶ [processor task] ──boundary──▶ reactor

with an event source (stream, polling):

  [event source] ──mpsc──┐
                         ├──▶ [processor task] ──boundary──▶ reactor
  [socket task]  ──mpsc──┘
```

- The **socket task** always runs. It takes bytes pushed from outside (a
  WebSocket, a channel) and puts them on the merge channel. So every type can
  also take pushed events, which helps tests and manual injection.
- The **event source** is an optional task that pulls from a backend (a broker,
  a timer, a database) and writes to the same merge channel. It owns its state,
  so it runs at the same time as the processor with no shared borrow.
- The **processor task** owns the accumulator and calls `process()`.

## The five types

**Passthrough.** No event source and no state. A pushed event becomes a
boundary at once. Use it when the upstream system has done the work and only
needs to hand Cloacina a value. There is nothing to save, so a boundary lost
during a restart must be sent again. Its health is `SocketOnly`, always healthy.
In a packaged graph every host-side accumulator is a passthrough (see
[Packages and the FFI boundary](../packaging/)).

**Stream.** Subscribes to a topic on a broker and reads messages in order. The
broker offset is what resumes the stream after a restart: no boundary is lost
while the broker keeps the data. With `state = T`, the function gets a
`&mut T` that it can update on each event. That state lives in memory; it is not
saved and starts again from its initial value after a restart. Health goes
`Connecting`, `Live`, and `Disconnected` while it retries.

**Polling.** Runs a function on a timer. The function returns `Option<T>`:
`None` means nothing changed, and no boundary is sent, so the graph does not fire
on every tick. The interval is the latency floor: with `5s`, a change can take
up to 5 seconds to reach the reactor. Use it for databases, REST APIs, and slow
reference data. The last value is saved and loaded at start.

**Batch.** Buffers events and sends them as one boundary. It flushes when the
`flush_interval` timer ends, when the buffer reaches `max_buffer_size`, or when
the reactor signals after each firing that completed. Use it for windows and for
one firing per batch in place of one per event. The buffer is saved, so a
restart does not drop it.

**State.** `#[state_accumulator(capacity = N)]` (Python
`@cloaca.state_accumulator(capacity=N)`) holds a `VecDeque<T>` that the graph
itself writes to. It saves the window on each write and sends the whole window
as a boundary, so the output of one traversal is an input of the next, for
example a rolling window of recent ticks. A positive capacity is a bounded
window (the oldest value goes first), a negative capacity has no bound, and `0`
is a sink that sends nothing back. At start the saved window is loaded and sent
to the reactor.

```rust
#[state_accumulator(capacity = 100)]
fn tick_window() -> VecDeque<Tick>;
```

## Saved state

A `CheckpointHandle` saves and loads state for one accumulator, keyed by
`(graph_name, accumulator_name)`. The values are bincode-encoded. Saving needs a
DAL: on the server there is one; under the embedded wrapper there is none, and
nothing is saved.

## Stream backends

Stream accumulators do not depend on a broker. A backend implements
`StreamBackend` (`connect`, `recv`, `commit`, `current_offset`) and registers
under a type name with `runtime.register_stream_backend(...)`. A
`#[stream_accumulator(type = "my-broker", ...)]` finds its backend by that name
when the graph loads.

The core crate ships no broker. The Kafka client lives in the provider crate
`cloacina-provider-kafka`, a native provider that wraps `rdkafka`. Broker
addresses are read at run time, for example from a `CLOACINA_VAR_` variable, and
are not built into a package.

## Health

Each accumulator reports its health on a watch channel, and the reactor reads
all of them:

```text
Starting ──▶ Connecting ──▶ Live ◀──▶ Disconnected
```

- `Starting`: loading the checkpoint.
- `Connecting`: checkpoint loaded, connecting to the source; the socket already
  takes pushes.
- `Live`: connected and sending boundaries.
- `Disconnected`: was live, lost the source, retrying; the socket still works.
- `SocketOnly`: a passthrough, always healthy.

The reactor goes `Starting`, `Warming`, `Live` as its accumulators become
healthy. A `Disconnected` accumulator moves it to `Degraded`, where it fires on
the last cached value of that source and does not stop.

## What accumulators do not do

Windowed, watermarked or exactly-once aggregation across partitions is not the
work of an accumulator. Run a stream processor for that (Kafka Streams, Flink)
and have it write its result to a topic; a stream accumulator then reads the
result. Owning that problem would mean building again what those systems
already do well, so the accumulator interface stays narrow on purpose.

## See also

- [Computation graph architecture](../architecture/): where accumulators sit.
- [Choosing accumulator types](../../../how-to/computation-graphs/accumulator-types/).
- [Packages and the FFI boundary](../packaging/): accumulators in packaged
  graphs.
