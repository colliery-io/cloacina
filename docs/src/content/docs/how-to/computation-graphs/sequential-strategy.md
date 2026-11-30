---
title: "Using Sequential Input Strategy"
description: "How to configure a reactor to process every boundary in order rather than collapsing to the latest"
sidebar:
  order: 70
---

This guide tells you when to use `InputStrategy::Sequential` in place of the default `InputStrategy::Latest`, and how to set it.

## Prerequisites

- You know the reactor model (see [tutorial 12: a full multi-source graph](../../../tutorials/embed/12-full-pipeline/)).
- You have accumulators and a reactor that work.

## Latest and Sequential

The reactor keeps the boundaries that it receives in a cache, keyed by source name. The input strategy sets what the reactor does with new boundaries before the graph fires:

| Strategy | Cache behaviour | Guarantee |
|----------|----------------|-----------|
| `Latest` | Writes over the previous boundary of that source | The graph always sees the newest data. It can skip values between two traversals |
| `Sequential` | Puts each boundary in a queue, in the order of arrival, and applies them to the cache one at a time | With `when_any`, the graph runs one traversal for each boundary. It skips no event (see [Sequential and the reaction criteria](#sequential-and-the-reaction-criteria) for `when_all`) |

### When to use Latest (the default)

Latest is the correct choice for most event-driven graphs:

- Price feeds, sensor readings and configuration, where you want the most recent value.
- High-volume sources where a value between two traversals has no meaning alone.
- A graph that gives the same result for the same data, where it is safe to skip old values.

### When to use Sequential

Use Sequential when the graph must process each boundary:

- **Audit trails**: each event has its own business meaning and must show in the results.
- **Financial ledgers**: the graph must count each transaction separately.
- **Event sourcing**: you replay history and each step is important.
- **Workflow triggers**: each boundary causes a different side effect.

If a source emits 10 boundaries before the graph can run, Latest runs one traversal with the 10th value. Sequential runs 10 traversals, in the order of arrival.

## Set Sequential

In a package, set `input_strategy = "sequential"` in the `[metadata]` of `package.toml` (see [Input strategy](../accumulator-types/#input-strategy)).

The `#[reactor(...)]` macro has no `input_strategy` argument. In embedded use, set the strategy on the runtime constructor `Reactor::new(...)`:

```rust
use cloacina::computation_graph::reactor::{Reactor, ReactionCriteria, InputStrategy};

let reactor = Reactor::new(
    graph_fn,
    ReactionCriteria::WhenAny,
    InputStrategy::Sequential,   // <-- process every boundary
    boundary_rx,
    manual_rx,
    shutdown_rx,
);
```

## Sequential and the reaction criteria

With `Sequential`, the reactor applies its reaction criteria as with `Latest`. Each boundary marks its source as new. After each boundary, the graph runs if the criteria are met, and then the marks clear:

- `when_any`: each boundary of a listed source meets the criteria, so each one causes one traversal.
- `when_all(a, b)`: the graph runs after the boundary that gives each listed source a new value. A boundary of `a` alone causes no traversal.

This is the one exception to "skips no event". Under `when_all`, a boundary that a later boundary of the same source replaces before the next traversal gets no traversal of its own. With the queue `a1 a2 b1`, the graph runs one time and sees `a2` and `b1`.

A reactor with a WASM reactor constructor (`from` and `constructor` on `#[reactor]`, or `with_evaluator`) has no criteria of its own: the constructor's `evaluate` decides. With `Sequential`, the reactor calls `evaluate` after each boundary, with the cache that holds that boundary, and the graph runs when `evaluate` says to fire.

A manual force fire (`ForceFire`, `FireWith`) does not read the criteria or call `evaluate`: each queued boundary causes one traversal.

## How the queue works

With `InputStrategy::Sequential`, the receiver task does not change the shared cache at once. It adds each `(source, bytes)` pair to the end of a queue.

When the executor starts, it drains the queue one item at a time:

1. Save the queue state to the DAL.
2. Remove the first item from the queue.
3. Update the cache with that boundary, and mark its source as new.
4. If the reaction criteria are met, run the graph with a snapshot of the current cache, and clear the marks. With a WASM reactor constructor, `evaluate` decides in place of the criteria.
5. If the traversal completes, save the reactor state to the DAL again.
6. Do steps 2 to 5 again until the queue is empty. If the last boundaries caused no traversal, save the reactor state.

Thus, with `when_any`, if five boundaries arrive before the executor runs, the graph fires five times in sequence. Each time, the cache has exactly one more boundary.

If the reactor is paused, the executor does not drain the queue. The boundaries stay in the queue.

## Crash recovery

The reactor saves the queue to the DAL before each drain. If the process crashes during a drain, the items that stay in the queue are not lost. The reactor loads them again at restart and runs them. Thus the Sequential strategy delivers each boundary at least once.

## Example: an audit trail graph

```rust
use std::sync::Arc;

use cloacina::computation_graph::accumulator::{
    accumulator_runtime, shutdown_signal, AccumulatorContext, AccumulatorRuntimeConfig,
    BoundarySender,
};
use cloacina::computation_graph::reactor::{
    CompiledGraphFn, InputStrategy, ReactionCriteria, Reactor,
};
use cloacina::computation_graph::types::{serialize, GraphResult, InputCache, SourceName};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserAction {
    pub user_id: String,
    pub action: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub user_id: String,
    pub action: String,
    pub timestamp_ms: u64,
    pub processed_at_ms: u64,
}

#[cloacina_macros::reactor(
    name = "audit_pipeline_reactor",
    accumulators = [actions],
    criteria = when_any(actions),
)]
pub struct AuditPipelineReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("audit_pipeline_reactor"),
    graph = {
        record(actions),
    }
)]
pub mod audit_pipeline {
    use super::*;

    pub async fn record(actions: Option<&UserAction>) -> AuditRecord {
        let action = actions.expect("when_any guarantees actions is Some");
        AuditRecord {
            user_id: action.user_id.clone(),
            action: action.action.clone(),
            timestamp_ms: action.timestamp_ms,
            processed_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }
}

// Passthrough accumulator — events arrive via socket as raw bytes;
// the implementor owns deserialization.
struct ActionAccumulator;

#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for ActionAccumulator {
    type Output = UserAction;

    fn process(&mut self, event: Vec<u8>) -> Option<UserAction> {
        cloacina::computation_graph::types::deserialize(&event).ok()
    }
}

#[tokio::main]
async fn main() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(256);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(256);
    let sender = BoundarySender::new(boundary_tx, SourceName::new("actions"));
    let ctx = AccumulatorContext {
        output: sender,
        name: "actions".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };
    tokio::spawn(accumulator_runtime(
        ActionAccumulator,
        ctx,
        socket_rx,
        AccumulatorRuntimeConfig::default(),
    ));

    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let processed = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let processed_inner = processed.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let p = processed_inner.clone();
        Box::pin(async move {
            let result = audit_pipeline_compiled(&cache).await;
            if let GraphResult::Completed { ref outputs, .. } = result {
                p.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                for output in outputs {
                    if let Some(record) = output.downcast_ref::<AuditRecord>() {
                        println!("Audit: {:?}", record);
                    }
                }
            }
            result
        })
    });

    let reactor = Reactor::new(
        graph_fn,
        ReactionCriteria::WhenAny,
        InputStrategy::Sequential,   // every action gets its own execution
        boundary_rx,
        manual_rx,
        shutdown_rx,
    );
    tokio::spawn(reactor.run());

    // Send three actions in rapid succession
    let actions = vec![
        UserAction { user_id: "alice".into(), action: "login".into(), timestamp_ms: 1000 },
        UserAction { user_id: "alice".into(), action: "view_report".into(), timestamp_ms: 1001 },
        UserAction { user_id: "alice".into(), action: "export_csv".into(), timestamp_ms: 1002 },
    ];

    for action in actions {
        socket_tx.send(serialize(&action).unwrap()).await.unwrap();
    }

    // With Latest, the graph would fire once and only see "export_csv".
    // With Sequential, the graph fires three times — once per action.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    println!("Total executions: {}", processed.load(std::sync::atomic::Ordering::SeqCst)); // 3

    shutdown_tx.send(true).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}
```

## Performance considerations

Sequential costs more for each event than Latest. Each boundary causes one full traversal and one save to the DAL. For a high-volume source, this cost can limit the throughput. With a WASM reactor constructor, each boundary also costs one `evaluate` call into the WASM sandbox, also a boundary that causes no traversal.

If you need guaranteed delivery at high volume, use Sequential with a [batch accumulator](../accumulator-types/#batch). The batch accumulator puts many events into one boundary. Then Sequential runs one traversal for each batch, in order.

## Related

- [Choosing and using accumulator types](../accumulator-types/)
- [How to use when_all reaction criteria](../when-all-criteria/)
