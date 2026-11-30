---
title: "Using when_all Reaction Criteria"
description: "How to configure a computation graph to fire only after all input sources have emitted"
sidebar:
  order: 30
---

This guide shows how to use the `when_all` reaction criteria. With `when_all`, a computation graph waits until each input source has emitted at least once.

## Prerequisites

- You know the reactor model (see [tutorial 12: a full multi-source graph](../../../tutorials/embed/12-full-pipeline/)).
- You have a computation graph with more than one named input.

## when_any and when_all

The reactor evaluates its dirty flags each time a boundary arrives. The two criteria need different conditions before the reactor fires:

| Criteria | Fires when |
|----------|-----------|
| `when_any` | At least one source has new data since the last traversal |
| `when_all` | Each declared source has emitted at least once since the last traversal |

Use `when_any` when each source is sufficient alone, so that the graph can make a useful result from one input. Most streaming graphs that need low latency use `when_any`.

Use `when_all` when your graph function needs data from each source to make a valid result. For example, a graph joins two independent feeds. If it runs before both feeds arrive, the result has no meaning, because some inputs are `None`.

## Declare when_all on the reactor

The firing criteria are part of the `#[reactor]` declaration, not of the graph. To change from `when_any` to `when_all`, change the `criteria = ...` clause of the reactor. The `#[computation_graph]` macro refers to the reactor by name, so it does not change:

```rust
#[cloacina_macros::reactor(
    name = "market_pipeline_reactor",
    accumulators = [orderbook, pricing],
    criteria = when_all(orderbook, pricing),
)]
pub struct MarketPipelineReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("market_pipeline_reactor"),
    graph = {
        combine(orderbook, pricing) -> evaluate,
        evaluate -> signal,
    }
)]
pub mod market_pipeline {
    // ...
}
```

The source names in `criteria = when_all(...)` must agree with the `accumulators` list of the reactor and with the parameter names of your entry node function.

## How dirty flags work with when_all

The reactor keeps one dirty flag for each source. When a boundary arrives, the reactor sets the flag of its source. The executor checks the flags:

- `when_any`: the reactor fires if one or more flags are `true`.
- `when_all`: the reactor fires only when all flags are `true`.

After each traversal, the reactor clears all flags. Thus the next traversal again needs all sources to emit.

:::caution
For `when_all`, the reactor must know the full set of expected source names at startup. Then it starts the dirty flags of all sources at `false`. If the reactor does not know the sources, it has only the flags of the sources that it saw. Then `all_set()` returns `true` when the first source emits.
:::

When the scheduler loads a graph, it gives the expected sources to the reactor. If you make the reactor yourself with `Reactor::new`, give the expected sources:

```rust
use cloacina::computation_graph::reactor::{Reactor, ReactionCriteria, InputStrategy};
use cloacina::computation_graph::types::SourceName;

let reactor = Reactor::new(
    graph_fn,
    ReactionCriteria::WhenAll,
    InputStrategy::Latest,
    boundary_rx,
    manual_rx,
    shutdown_rx,
)
.with_expected_sources(vec![
    SourceName::new("orderbook"),
    SourceName::new("pricing"),
]);
```

## Complete example

This example changes the `when_any` graph of tutorial 12 to `when_all`. The graph does not fire on the first order book push. It waits until the pricing source also emits.

```rust
use std::sync::atomic::{AtomicU32, Ordering};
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
pub struct OrderBookUpdate { pub best_bid: f64, pub best_ask: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingUpdate { pub mid_price: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketView { pub spread: f64, pub mid_price: f64, pub pricing_mid: f64 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradingSignal { pub action: String, pub confidence: f64 }

// Same wiring as tutorial 12, but the reactor now uses when_all
#[cloacina_macros::reactor(
    name = "market_pipeline_reactor",
    accumulators = [orderbook, pricing],
    criteria = when_all(orderbook, pricing),   // <-- changed from when_any
)]
pub struct MarketPipelineReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("market_pipeline_reactor"),
    graph = {
        combine(orderbook, pricing) -> evaluate,
        evaluate -> signal,
    }
)]
pub mod market_pipeline {
    use super::*;

    pub async fn combine(
        orderbook: Option<&OrderBookUpdate>,
        pricing: Option<&PricingUpdate>,
    ) -> MarketView {
        let (spread, mid) = match orderbook {
            Some(ob) => (ob.best_ask - ob.best_bid, (ob.best_ask + ob.best_bid) / 2.0),
            None => (0.0, 0.0),
        };
        MarketView {
            spread,
            mid_price: mid,
            pricing_mid: pricing.map(|p| p.mid_price).unwrap_or(0.0),
        }
    }

    pub async fn evaluate(view: &MarketView) -> TradingSignal {
        TradingSignal {
            action: if view.spread < 0.5 { "TRADE".into() } else { "WAIT".into() },
            confidence: 1.0 - view.spread.min(1.0),
        }
    }

    pub async fn signal(input: &TradingSignal) -> TradingSignal { input.clone() }
}

// Accumulators receive raw event bytes and own deserialization.
use cloacina::computation_graph::types::deserialize;

struct OrderBookAccumulator;
#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for OrderBookAccumulator {
    type Output = OrderBookUpdate;
    fn process(&mut self, event: Vec<u8>) -> Option<OrderBookUpdate> {
        deserialize(&event).ok()
    }
}

struct PricingAccumulator;
#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for PricingAccumulator {
    type Output = PricingUpdate;
    fn process(&mut self, event: Vec<u8>) -> Option<PricingUpdate> {
        deserialize(&event).ok()
    }
}

#[tokio::main]
async fn main() {
    let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(32);
    let (shutdown_tx, shutdown_rx) = shutdown_signal();

    // Accumulator: order book
    let (ob_socket_tx, ob_socket_rx) = tokio::sync::mpsc::channel(10);
    let ob_sender = BoundarySender::new(boundary_tx.clone(), SourceName::new("orderbook"));
    let ob_ctx = AccumulatorContext {
        output: ob_sender,
        name: "orderbook".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };
    tokio::spawn(accumulator_runtime(
        OrderBookAccumulator, ob_ctx, ob_socket_rx, AccumulatorRuntimeConfig::default(),
    ));

    // Accumulator: pricing
    let (pr_socket_tx, pr_socket_rx) = tokio::sync::mpsc::channel(10);
    let pr_sender = BoundarySender::new(boundary_tx, SourceName::new("pricing"));
    let pr_ctx = AccumulatorContext {
        output: pr_sender,
        name: "pricing".to_string(),
        shutdown: shutdown_rx.clone(),
        checkpoint: None,
        health: None,
    };
    tokio::spawn(accumulator_runtime(
        PricingAccumulator, pr_ctx, pr_socket_rx, AccumulatorRuntimeConfig::default(),
    ));

    // Reactor with WhenAll and seeded expected sources
    let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
    let fire_count = Arc::new(AtomicU32::new(0));
    let fire_count_inner = fire_count.clone();

    let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
        let fc = fire_count_inner.clone();
        Box::pin(async move {
            fc.fetch_add(1, Ordering::SeqCst);
            market_pipeline_compiled(&cache).await
        })
    });

    let reactor = Reactor::new(
        graph_fn,
        ReactionCriteria::WhenAll,       // require all sources
        InputStrategy::Latest,
        boundary_rx,
        manual_rx,
        shutdown_rx,
    )
    .with_expected_sources(vec![         // seed dirty flags
        SourceName::new("orderbook"),
        SourceName::new("pricing"),
    ]);
    tokio::spawn(reactor.run());

    // Push only order book — reactor does NOT fire (pricing not yet received)
    ob_socket_tx.send(
        serialize(&OrderBookUpdate { best_bid: 100.0, best_ask: 100.10 }).unwrap()
    ).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    println!("After orderbook only — fires: {}", fire_count.load(Ordering::SeqCst)); // 0

    // Push pricing — now both sources have emitted, reactor fires once
    pr_socket_tx.send(
        serialize(&PricingUpdate { mid_price: 100.05 }).unwrap()
    ).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    println!("After pricing too — fires: {}", fire_count.load(Ordering::SeqCst)); // 1

    // After firing, flags are cleared. Next push from either source alone does NOT fire.
    // Both sources must emit again before the next execution.
    ob_socket_tx.send(
        serialize(&OrderBookUpdate { best_bid: 99.5, best_ask: 100.5 }).unwrap()
    ).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    println!("After second orderbook alone — fires: {}", fire_count.load(Ordering::SeqCst)); // still 1

    shutdown_tx.send(true).unwrap();
}
```

## Behaviour summary

1. At startup, the reactor sets the dirty flag of each expected source to `false`.
2. Each boundary from a source sets the flag of that source to `true`.
3. The executor fires only when all flags are `true`.
4. After the firing, the reactor sets all flags to `false` again.
5. The next traversal needs all sources to emit again.

Thus `when_all` means "at least one new boundary from each source in each cycle", not "at the same time". If source A emits 10 times before source B emits once, the reactor fires once, with the latest boundary from A.

`when_all` applies with `InputStrategy::Latest` and with `InputStrategy::Sequential`. With `Sequential`, the reactor applies the queued boundaries to the cache in order. It checks the dirty flags after each boundary. Thus, when a source emits again before the traversal, its earlier boundary gets no traversal of its own. For more, see [Sequential and the reaction criteria](../sequential-strategy/#sequential-and-the-reaction-criteria).

## Related

- [Choosing and using accumulator types](../accumulator-types/)
- [How to use sequential input strategy](../sequential-strategy/)
