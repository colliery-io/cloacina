---
title: "Reaction Criteria and Input Strategy"
description: "How to choose when_any or when_all, and how to configure a reactor to process every boundary in order rather than collapsing to the latest"
sidebar:
  order: 70
---

This guide tells you how to set the reaction criteria and the input strategy of a reactor.

## Reaction criteria: when_any and when_all

The reactor keeps one dirty flag for each source. A boundary sets the flag of its source. Each traversal clears all flags.

| Criteria | Fires when |
|----------|-----------|
| `when_any` | At least one source has new data since the last traversal |
| `when_all` | Each declared source has emitted at least once since the last traversal |

Use `when_all` when the graph needs data from each source, for example a join of two feeds. `when_all` means "at least one new boundary from each source in each cycle", not "at the same time". If source A emits 10 times before source B emits once, the reactor fires once, with the latest boundary from A.

The criteria are part of the `#[reactor]` declaration, not of the graph. The `#[computation_graph]` macro refers to the reactor by name, so it does not change:

```rust
#[cloacina_macros::reactor(
    name = "market_pipeline_reactor",
    accumulators = [orderbook, pricing],
    criteria = when_all(orderbook, pricing),
)]
pub struct MarketPipelineReactor;
```

The source names in `when_all(...)` must agree with the `accumulators` list of the reactor and with the parameter names of your entry node function.

:::caution
For `when_all`, the reactor must know the full set of expected source names at startup, so that all flags start at `false`. If the reactor does not know the sources, it has only the flags of the sources that it saw. Then `all_set()` returns `true` when the first source emits.
:::

When the scheduler loads a graph, it gives the expected sources to the reactor. If you make the reactor yourself with `ReactorRuntime::new`, give them with `with_expected_sources`:

```rust
let reactor = ReactorRuntime::new(
    graph_fn,
    ReactionMode::WhenAll,
    InputStrategy::Latest,
    boundary_rx,
    manual_rx,
    shutdown_rx,
)
.with_expected_sources(vec![SourceName::new("orderbook"), SourceName::new("pricing")]);
```

## Input strategy: Latest and Sequential

The reactor keeps the boundaries that it receives in a cache, keyed by source name. The input strategy sets what the reactor does with new boundaries before the graph fires:

| Strategy | Cache behaviour | Guarantee |
|----------|----------------|-----------|
| `Latest` (default) | Writes over the previous boundary of that source | The graph always sees the newest data. It can skip values between two traversals |
| `Sequential` | Puts each boundary in a queue, in the order of arrival, and applies them to the cache one at a time | With `when_any`, the graph runs one traversal for each boundary. It skips no event (see [Sequential and the reaction criteria](#sequential-and-the-reaction-criteria) for `when_all`) |

Use Sequential when the graph must process each boundary, for example an audit trail or a ledger. If a source emits 10 boundaries before the graph can run, Latest runs one traversal with the 10th value. Sequential runs 10 traversals, in the order of arrival.

### Set Sequential

In a package, set `input_strategy = "sequential"` in the `[metadata]` of `package.toml` (see [Input strategy](../accumulator-types/#input-strategy)).

The `#[reactor(...)]` macro has no `input_strategy` argument. In embedded use, set the strategy on the runtime constructor:

```rust
let reactor = ReactorRuntime::new(
    graph_fn,
    ReactionMode::WhenAny,
    InputStrategy::Sequential,   // process every boundary
    boundary_rx,
    manual_rx,
    shutdown_rx,
);
```

### Sequential and the reaction criteria

With `Sequential`, the reactor checks its criteria after each queued boundary. Under `when_any`, each boundary causes one traversal. Under `when_all(a, b)`, a boundary of `a` alone causes no traversal. This is the one exception to "skips no event". Under `when_all`, a later boundary of the same source can replace a boundary before the next traversal. With the queue `a1 a2 b1`, the graph runs one time and sees `a2` and `b1`.

A reactor with a WASM reactor constructor (`from` and `constructor` on `#[reactor]`, or `with_evaluator`) has no criteria of its own: the constructor's `evaluate` decides. With `Sequential`, the reactor calls `evaluate` after each boundary, with the cache that holds that boundary, and the graph runs when `evaluate` says to fire.

A manual force fire (`ForceFire`, `FireWith`) does not read the criteria or call `evaluate`: each queued boundary causes one traversal.

### How the queue works

With `Sequential`, the receiver task does not change the shared cache at once. It adds each `(source, bytes)` pair to the end of a queue. When the executor starts, it drains the queue one item at a time:

1. Save the queue state to the DAL.
2. Remove the first item from the queue.
3. Update the cache with that boundary, and mark its source as new.
4. If the reaction criteria are met, run the graph with a snapshot of the current cache, and clear the marks. With a WASM reactor constructor, `evaluate` decides in place of the criteria.
5. If the traversal completes, save the reactor state to the DAL again.
6. Do steps 2 to 5 again until the queue is empty. If the last boundaries caused no traversal, save the reactor state.

While the reactor pauses, the executor does not drain the queue.

### Crash recovery

The reactor saves the queue to the DAL before each drain. If the process crashes during a drain, the reactor loads the remaining items again at restart and runs them. It does not wait for a new boundary. Thus the Sequential strategy delivers each boundary in the saved queue at least once.

A boundary whose run failed leaves the queue. It does not run again, also not after a restart. To repeat the work after a failure, put the retry in the graph, or send the event again.

A graph of a different package also gets the saved queue. A server, a daemon and an agent first load all the packages that they have. The reactor fires after that. During the load, the reactor takes new boundaries and keeps them in the queue. If a package does not load, its graph does not get the saved queue. The reactor waits 5 minutes at most.

If your program loads the graphs itself through `ComputationGraphScheduler`, hold the reactor:

1. Call `hold_first_fires` before you load the reactor.
2. Load the reactor and bind each graph.
3. Drop the value that `hold_first_fires` returned.

Without that call, a reactor with a saved queue waits for its first graph only, and 10 seconds at most.

### The queue on a server

On a server without single trust the reactor runs on an agent. Its state store is the checkpoint that the agent sends to the server: the queue is part of it.

The queue has a cap, `--reactor-queue-max-bytes` (1 MiB of values by default; `0` is no cap). At the cap the reactor takes no new value from its accumulators until the queue is shorter. The reactor drops nothing: the accumulators wait. The size limits of a checkpoint do not count the queue. After a restart or a failover the reactor goes on from the queue of the last stored checkpoint.

### Performance

Under Sequential, each boundary causes one full traversal and one save to the DAL, which can limit the throughput. With a WASM reactor constructor, each boundary also costs one `evaluate` call into the WASM sandbox. For guaranteed delivery at high volume, put many events into one boundary with a [batch accumulator](../accumulator-types/#batch).
