---
title: "12 — A Graph with Many Sources"
description: "Connect two accumulators to one reactor, and handle optional inputs from many sources in a computation graph"
sidebar:
  order: 22
---

In this tutorial, you build a computation graph with two independent data sources: an order book feed and a pricing feed.
The two sources send data to one reactor. The graph fires when one of the sources sends new data.
It combines the data of the two sources into a trading signal.

This tutorial uses Rust only. For the Python API of accumulators and reactors, see
[Accumulators](../11-accumulators/) and [Routing](../13-routing/).

## What you learn

- How many accumulators use one boundary channel
- `when_any` with many sources: the graph fires on each update
- Entry nodes with many `Option<&T>` inputs, and how to handle missing data
- How `InputStrategy::Latest` keeps the newest value of each source in the cache
- How the cache keeps the value of a source when a different source sends data

## Prerequisites

- You completed [Tutorial 11 — Accumulators](../11-accumulators/).

## The complete example

The full source is in [`examples/tutorials/computation-graphs/library/09-full-pipeline`](https://github.com/colliery-io/cloacina/tree/main/examples/tutorials/computation-graphs/library/09-full-pipeline).

To run it, use this command from the root of the repository:

```bash
angreal demos tutorials rust 09
```

The example directory keeps its old number (`09`). Thus the command number is not the same as the tutorial number.

---

## Step 1: Define boundary types for two sources

This graph combines order book data with a separate pricing feed.

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBookUpdate {
    pub best_bid: f64,
    pub best_ask: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingUpdate {
    pub mid_price: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketView {
    pub spread: f64,
    pub mid_price: f64,
    pub pricing_mid: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradingSignal {
    pub action: String,
    pub confidence: f64,
}
```

---

## Step 2: Declare the graph with two sources

The reactor lists `orderbook` and `pricing` as accumulators and as the arguments of `criteria`.
The entry node of the graph lists them as inputs.

```rust
#[cloacina_macros::reactor(
    name = "market_pipeline_reactor",
    accumulators = [orderbook, pricing],
    criteria = when_any(orderbook, pricing),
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

    /// Entry node: combines data from both sources.
    /// Both inputs are Option<&T> — either may be None if that source
    /// hasn't emitted yet.
    pub async fn combine(
        orderbook: Option<&OrderBookUpdate>,
        pricing: Option<&PricingUpdate>,
    ) -> MarketView {
        let (spread, mid) = match orderbook {
            Some(ob) => (ob.best_ask - ob.best_bid, (ob.best_ask + ob.best_bid) / 2.0),
            None => (0.0, 0.0),
        };
        let pricing_mid = pricing.map(|p| p.mid_price).unwrap_or(0.0);
        MarketView { spread, mid_price: mid, pricing_mid }
    }

    pub async fn evaluate(view: &MarketView) -> TradingSignal {
        let confidence = if view.spread > 0.0 && view.pricing_mid > 0.0 {
            let diff = (view.mid_price - view.pricing_mid).abs();
            1.0 - (diff / view.mid_price).min(1.0)
        } else {
            0.0
        };

        let action = if confidence > 0.8 {
            "TRADE".to_string()
        } else if confidence > 0.5 {
            "MONITOR".to_string()
        } else {
            "WAIT".to_string()
        };

        TradingSignal { action, confidence }
    }

    pub async fn signal(input: &TradingSignal) -> TradingSignal {
        input.clone()
    }
}
```

The important difference from tutorial 10: `combine` takes two `Option<&T>` parameters.
The graph fires when _one_ of the sources sends data. Thus the other source can have no value yet.
Your code must handle `None`.

---

## Step 3: Two passthrough accumulators

Each accumulator only passes the data through. The logic is in the graph.

```rust
struct OrderBookAccumulator;

#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for OrderBookAccumulator {
    type Output = OrderBookUpdate;

    fn process(&mut self, event: Vec<u8>) -> Option<OrderBookUpdate> {
        // `process` receives raw serialized bytes — deserialize, then pass through.
        let update: OrderBookUpdate =
            cloacina::computation_graph::types::deserialize(&event).ok()?;
        Some(update)
    }
}

struct PricingAccumulator;

#[async_trait::async_trait]
impl cloacina::computation_graph::Accumulator for PricingAccumulator {
    type Output = PricingUpdate;

    fn process(&mut self, event: Vec<u8>) -> Option<PricingUpdate> {
        let update: PricingUpdate =
            cloacina::computation_graph::types::deserialize(&event).ok()?;
        Some(update)
    }
}
```

---

## Step 4: One boundary channel, two accumulators

The two accumulators send to the **same** `boundary_tx`. Each one has its own `BoundarySender` with a different `SourceName`.
The reactor receives all messages on one channel and puts each value in the cache entry of its name.

```rust
// Shared boundary channel — both accumulators send to the same reactor
let (boundary_tx, boundary_rx) = tokio::sync::mpsc::channel(32);
let (shutdown_tx, shutdown_rx) = shutdown_signal();

// --- Accumulator 1: Order Book ---
let (ob_socket_tx, ob_socket_rx) = tokio::sync::mpsc::channel(10);
let ob_sender = BoundarySender::new(boundary_tx.clone(), SourceName::new("orderbook"));
let ob_ctx = AccumulatorContext {
    output: ob_sender,
    name: "orderbook".to_string(),
    shutdown: shutdown_rx.clone(),
    checkpoint: None,
    health: None,
};
let _ob_handle = tokio::spawn(accumulator_runtime(
    OrderBookAccumulator,
    ob_ctx,
    ob_socket_rx,
    AccumulatorRuntimeConfig::default(),
));

// --- Accumulator 2: Pricing ---
// Note: boundary_tx (not .clone()) — the last sender, no clone needed
let (pr_socket_tx, pr_socket_rx) = tokio::sync::mpsc::channel(10);
let pr_sender = BoundarySender::new(boundary_tx, SourceName::new("pricing"));
let pr_ctx = AccumulatorContext {
    output: pr_sender,
    name: "pricing".to_string(),
    shutdown: shutdown_rx.clone(),
    checkpoint: None,
    health: None,
};
let _pr_handle = tokio::spawn(accumulator_runtime(
    PricingAccumulator,
    pr_ctx,
    pr_socket_rx,
    AccumulatorRuntimeConfig::default(),
));
```

Clone `boundary_tx` for the first accumulator, and move the original into the second. The channel stays open while one of the senders exists.

---

## Step 5: Reactor that prints signals

```rust
let (_manual_tx, manual_rx) = tokio::sync::mpsc::channel(10);
let fire_count = Arc::new(AtomicU32::new(0));
let fire_count_inner = fire_count.clone();

let graph_fn: CompiledGraphFn = Arc::new(move |cache: InputCache| {
    let fc = fire_count_inner.clone();
    Box::pin(async move {
        fc.fetch_add(1, Ordering::SeqCst);
        let result = market_pipeline_compiled(&cache).await;
        if let GraphResult::Completed { outputs, .. } = &result {
            for output in outputs {
                if let Some(signal) = output.downcast_ref::<TradingSignal>() {
                    println!(
                        "    -> Signal: {} (confidence: {:.2})",
                        signal.action, signal.confidence
                    );
                }
            }
        }
        result
    })
});

let reactor = Reactor::new(
    graph_fn,
    ReactionCriteria::WhenAny,
    InputStrategy::Latest,
    boundary_rx,
    manual_rx,
    shutdown_rx,
);
let _reactor_handle = tokio::spawn(reactor.run());
```

---

## Step 6: Send events and see the cache

```rust
use std::time::Duration;

// Send the order book first. Pricing is still None in the graph.
println!("1. Push order book (pricing not yet available):");
ob_socket_tx
    .send(serialize(&OrderBookUpdate { best_bid: 100.0, best_ask: 100.10 }).unwrap())
    .await.unwrap();
tokio::time::sleep(Duration::from_millis(150)).await;
// → graph fires, orderbook=Some(new), pricing=None → WAIT

// Send pricing. Now the two sources have data.
println!("2. Push pricing (both sources now available):");
pr_socket_tx
    .send(serialize(&PricingUpdate { mid_price: 100.05 }).unwrap())
    .await.unwrap();
tokio::time::sleep(Duration::from_millis(150)).await;
// → graph fires, orderbook=Some(cached), pricing=Some(new) → TRADE

// Send a new order book. The reactor fires with the cached pricing.
println!("3. Push updated order book (wider spread):");
ob_socket_tx
    .send(serialize(&OrderBookUpdate { best_bid: 99.50, best_ask: 100.50 }).unwrap())
    .await.unwrap();
tokio::time::sleep(Duration::from_millis(150)).await;
// → graph fires, orderbook=Some(new), pricing=Some(cached) → TRADE

// Send a price that is 5% away from the order book mid price.
println!("4. Push pricing update (divergent from order book):");
pr_socket_tx
    .send(serialize(&PricingUpdate { mid_price: 105.00 }).unwrap())
    .await.unwrap();
tokio::time::sleep(Duration::from_millis(150)).await;
// → graph fires, orderbook=Some(cached), pricing=Some(new) → TRADE, confidence 0.95
```

In step 2, you send only `pricing`, but the cache still has `orderbook` from step 1.
The reactor keeps all sources between fires. `InputStrategy::Latest` replaces a value on each update, but it never clears the cache.

---

## Expected output

The confidence is `1 - |mid_price - pricing_mid| / mid_price`.
In step 3, the mid price is 100.00 and the pricing is 100.05, so the confidence is 1.00.
In step 4, the pricing is 105.00, so the confidence is 0.95. This is more than 0.8, so the signal is `TRADE`.

```
=== Tutorial 09: Full Reactive Pipeline ===

Pipeline running: 2 accumulators → 1 reactor → compiled graph

1. Push order book (pricing not yet available):
    -> Signal: WAIT (confidence: 0.00)
   Fires: 1

2. Push pricing (both sources now available):
    -> Signal: TRADE (confidence: 1.00)
   Fires: 2

3. Push updated order book (wider spread):
    -> Signal: TRADE (confidence: 1.00)
   Fires: 3

4. Push pricing update (divergent from order book):
    -> Signal: TRADE (confidence: 0.95)
   Fires: 4

Shutting down...
Total fires: 4

=== Tutorial 09 Complete ===
```

---

## Summary

You built a computation graph with two sources:

- Two accumulators use one boundary channel. Each accumulator except the last gets `boundary_tx.clone()`.
- Each accumulator has its own `BoundarySender` with a different `SourceName`.
- The `InputCache` of the reactor keeps the newest value of each source between fires.
- Entry nodes take `Option<&T>` inputs. Thus the graph can fire before all sources have data.
- `ReactionCriteria::WhenAny` fires on each update of a source. The cache gives the values of the other sources.

## What's next?

- [Tutorial 13 — Routing](../13-routing/): add branches with enum dispatch. The output of a decision node selects the path through the graph.
