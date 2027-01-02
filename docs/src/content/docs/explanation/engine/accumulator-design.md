---
title: "Accumulator Design"
description: "Why there are five accumulator types, how an accumulator runs, what each one saves, and what accumulators leave to other systems"
sidebar:
  order: 20
---

An accumulator is the edge between the outside world and a computation graph: a
long-lived Tokio task that reads a source, turns raw events into typed
boundaries, and sends them to the reactor.

## Why five types

Data reaches a graph in different ways. Some comes from a broker that can replay
it. Some must be polled. Some is pushed by another process. Some means nothing
until it is aggregated. Some is the graph's own output, fed back as a window.

One abstraction for all of these would be large and leaky. Each of the five
types covers one way in, so each stays small and the hard part stays in the
broker, the poll interval or the aggregation code.

## process()

`process()` gets raw bytes, so the runtime does not depend on a format; the
accumulator macros add a JSON deserialize step. One task calls `process()` for
each event in turn, so `&mut self` needs no lock. `init()` runs once at start
and restores saved state. For the trait, see the
[computation graph reference](../../../reference/computation-graphs/).

## How an accumulator runs

Three tasks feed one merge channel:

- The **socket task** always runs and puts bytes pushed from outside (a
  WebSocket, a channel) on the merge channel, so every type can take pushed
  events, which helps tests and manual injection.
- The **event source** (stream and polling only) pulls from a backend and
  writes to the same channel. It owns its state, so it runs at the same time as
  the processor with no shared borrow.
- The **processor task** owns the accumulator and calls `process()`.

## The five types

**Passthrough.** No event source and no state. A pushed event becomes a
boundary at once. Use it when the upstream system has done the work and only
needs to hand Cloacina a value. Nothing is saved, so a boundary lost during a
restart must be sent again. In a packaged graph every host-side accumulator is a passthrough (see
[Packages and the FFI boundary](../packaging/)).

**Stream.** Subscribes to a topic on a broker and reads messages in order. The
broker offset is what resumes the stream after a restart. The source commits the
offset of a message only when the stored state of the reactor has the message. So
a kill loses no message while the broker keeps the data, and a message can come
two times. This needs a state store: without one, the source commits a message
when the reactor takes it. With `state = T`, the function gets a `&mut T` that it
can update on each event. That state is saved after each event and loaded at
start. After a kill, it can count a message two times.

**Polling.** Runs a function on a timer. The function returns `Option<T>`:
`None` means nothing changed and sends no boundary. The interval is the latency floor: with `5s`, a change can take
up to 5 seconds to reach the reactor. The last value is saved and loaded at start.

**Batch.** Buffers events and sends them as one boundary. It flushes when the
`flush_interval` timer ends or when the buffer reaches `max_buffer_size`. Use it for windows and for
one firing per batch in place of one per event. The buffer is saved, so a
restart does not drop it. A batch stays in the saved buffer until the saved
state of the reactor has it, so neither a stop nor a kill loses an event. See
[what a restart does with a batch](../../../how-to/computation-graphs/accumulator-types/#a-restart-with-events-in-the-buffer).

**State.** Holds a `VecDeque<T>` that the graph
itself writes to. It saves the window on each write and sends the whole window
as a boundary, so the output of one traversal is an input of the next, for
example a rolling window of recent ticks. A positive capacity is a bounded
window (the oldest value goes first), a negative capacity has no bound, and `0`
is a sink that sends nothing back. At start the saved window is loaded and sent
to the reactor.

## Saved state

A `CheckpointHandle` saves and loads state for one accumulator, keyed by
`(graph_name, accumulator_name)`. The values are bincode-encoded. Saving needs a
DAL: on the server there is one; under the embedded wrapper there is none, and
nothing is saved.

## Stream backends

Stream accumulators do not depend on a broker. A backend implements
`StreamBackend` (`connect`, `recv`, `commit`, `current_offset`) and registers
under a type name with `runtime.register_stream_backend(...)`;
`#[stream_accumulator(type = ...)]` finds it by that name when the graph loads.
The core crate ships no broker; the Kafka client is the native provider
`cloacina-provider-kafka`. Broker addresses are read at run time, for example
from a `CLOACINA_VAR_` variable, and are not built into a package.

## Health

Each accumulator reports its health (`Starting`, `Connecting`, `Live`,
`Disconnected`, or `SocketOnly` for a passthrough) to the reactor, which
holds its graph in `Warming` until all are healthy; see
[architecture](../architecture/#health).

## What accumulators do not do

Windowed, watermarked or exactly-once aggregation across partitions is not the
work of an accumulator. Run a stream processor for that (Kafka Streams, Flink)
and have a stream accumulator read its result topic. The interface stays narrow
on purpose: those systems already do this well.

## See also

- [Choosing accumulator types](../../../how-to/computation-graphs/accumulator-types/)
