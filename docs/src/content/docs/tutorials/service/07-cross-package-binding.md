---
title: "07 — Cross-Package Reactor Binding"
description: "Build a publisher package that owns a reactor, then bind a subscriber graph from a separate package to it."
sidebar:
  order: 17
---

In this tutorial, you build two packaged crates that work together across the FFI (foreign function interface) boundary.
**`pricing-publisher`** owns a reactor (`PriceReactor`).
**`pricing-subscriber`** declares a computation graph that binds to that reactor as its upstream.
You deploy them to a `cloacina-server`, and watch the reconciler load the two packages and connect them.
Then you unload them in the safe order.

## Prerequisites

- You completed [04 - Packaging a Computation Graph](../04-packaging/).
  You must know the flow for a packaged computation graph before you bind across packages.
- A `cloacina-server` and a `cloacina-compiler` from [01 - Deploy a Server](../01-deploy-a-server/).
- A tenant and a tenant API key, for example the `acme-prod` profile from tutorial 01, with the key in `$ACME_KEY`.

## Background: separate reactors and graphs

You declare reactors and computation graphs separately.
A reactor is a unit struct with `#[reactor(...)]`. It names the accumulators that it watches and its firing criteria (`when_any` or `when_all`).
A computation graph is a module with `#[computation_graph(...)]`. It declares its topology, and names the reactor that fires it with
`trigger = reactor("MyReactor")`.

The binding uses the name of the reactor, not a direct reference. Thus a reactor and its graphs do not have to be in the same crate.
The graphs can be in the package of the reactor or in different packages.
At load time, the reconciler finds `reactor("MyReactor")` by name in the reactor registry of the tenant.
Thus the reactor and its graphs must be in the **same tenant**.

This gives a useful pattern. A publisher package owns a reactor that sends events of wide interest, for example a price feed.
Many subscriber packages bind their own graphs to it.

## Step 1: Build the publisher package

```bash
cargo new --lib pricing-publisher
cd pricing-publisher
```

### `Cargo.toml`

```toml
[package]
name = "pricing-publisher"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-workflow = { version = "0.15", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.15"
cloacina-macros = "0.15"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

The compiler adds the build settings, as in [03 — Packaged Workflows](../03-packaged-workflows/).

### `package.toml`

```toml
[package]
name = "pricing-publisher"
version = "0.1.0"

[metadata]
workflow_name = "pricing_publisher"
language = "rust"
description = "Publishes a normalized price stream through a standalone reactor"
```

### `src/lib.rs`

```rust
use cloacina_macros::{passthrough_accumulator, reactor};

cloacina_workflow_plugin::package!();

#[reactor(
    name = "PriceReactor",
    accumulators = [raw_prices, normalized_prices],
    criteria = when_any(raw_prices, normalized_prices),
)]
pub struct PriceReactor;

#[passthrough_accumulator]
pub fn raw_prices(value: serde_json::Value) -> serde_json::Value {
    value
}

#[passthrough_accumulator]
pub fn normalized_prices(value: serde_json::Value) -> serde_json::Value {
    value
}
```

A passthrough accumulator function is a plain `fn`, not an `async fn`. Its argument is the event type, and its return type is the boundary type.

### Build and pack

```bash
cloacinactl package build .
cloacinactl package pack .
# pricing-publisher-0.1.0.cloacina
```

### Upload

```bash
cloacinactl package upload pricing-publisher-0.1.0.cloacina --tenant acme
```

After the compiler builds the package, the reconciler registers `PriceReactor` and its two accumulators in the computation graph scheduler.
The reactor then waits for boundary events on `raw_prices` and `normalized_prices`.

A reactor with no bound graph is in the **reactors** list, not in the graphs list. Make sure that it is there:

```bash
curl -s http://127.0.0.1:8080/v1/health/reactors \
    -H "Authorization: Bearer $ACME_KEY" | jq '.items[] | {name, accumulators, bound_graphs}'
# { "name": "PriceReactor", "accumulators": ["raw_prices", "normalized_prices"], "bound_graphs": [] }
```

## Step 2: Build the subscriber package

```bash
cd ..
cargo new --lib pricing-subscriber
cd pricing-subscriber
```

### `Cargo.toml`, `package.toml`

Use the same shape as the publisher, with a different `name`. Add `cloacina-computation-graph = "0.15"` to the dependencies,
for the runtime types of the graph macro. Set `workflow_name = "price_consumer"` in `[metadata]`. Do not add build settings.

### `src/lib.rs`

```rust
use serde::{Deserialize, Serialize};

cloacina_workflow_plugin::package!();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreOutput {
    pub ratio: f64,
}

// The binding across packages: the publisher package declares PriceReactor.
// The accumulator names must be accumulators that the reactor declares.
#[cloacina_macros::computation_graph(
    trigger = reactor("PriceReactor"),
    graph = {
        score(raw_prices, normalized_prices) -> publish,
    }
)]
pub mod price_consumer {
    use super::*;

    /// Entry node: receives the latest boundary from each accumulator.
    pub async fn score(
        raw_prices: Option<&serde_json::Value>,
        normalized_prices: Option<&serde_json::Value>,
    ) -> ScoreOutput {
        // Example logic over the two upstream feeds.
        let _ = (raw_prices, normalized_prices);
        ScoreOutput { ratio: 0.0 }
    }

    /// Terminal node: the host collects its output.
    pub async fn publish(scored: &ScoreOutput) -> serde_json::Value {
        serde_json::json!({"signal": scored.ratio})
    }
}
```

### Build, pack, upload

```bash
cloacinactl package build .
cloacinactl package pack .
cloacinactl package upload pricing-subscriber-0.1.0.cloacina --tenant acme
```

When the reconciler loads the subscriber package, the `load_graph()` function of the scheduler finds `PriceReactor` by name in the registry of the tenant.
It finds the reactor because the publisher package loaded it. Then it binds the new graph to that reactor.

If the server has no package with the reactor, the load of the graph fails. The error contains
`subscribes to reactor 'PriceReactor' but no such reactor is loaded`. Upload the publisher.
The server then loads the subscriber too.

To make sure that the reconciler bound the subscriber, read the reactors list. Its `bound_graphs` field now has the graph,
and the graph is in the graphs list:

```bash
curl -s http://127.0.0.1:8080/v1/health/reactors \
    -H "Authorization: Bearer $ACME_KEY" | jq '.items[] | {name, bound_graphs}'
# { "name": "PriceReactor", "bound_graphs": ["price_consumer"] }

cloacinactl graph status price_consumer --tenant acme
```

## Step 3: Send an event through the graph

The accumulators are passthrough accumulators. Send events to them through the WebSocket interface.
For the full WebSocket protocol, see [Tutorial 05](../05-websocket-events/).

The commands below use [`websocat`](https://github.com/vi/websocat) and `jq`.
To install `websocat`, run `cargo install websocat`.
The accumulator endpoint accepts only binary frames, so give `websocat` the `-b` flag.

```bash
# Get a single-use WebSocket ticket.
TICKET=$(curl -s -X POST http://127.0.0.1:8080/v1/auth/ws-ticket \
    -H "Authorization: Bearer $ACME_KEY" \
    | jq -r .ticket)

# Connect to raw_prices and send an event.
echo '{"symbol":"BTCUSD","price":42000}' | \
    websocat -b "ws://127.0.0.1:8080/v1/ws/accumulator/raw_prices?token=$TICKET"
```

The reactor fires on `when_any`, at the moment one of the accumulators gets a new boundary.
It fires the `price_consumer` graph of the subscriber with the boundaries in its cache, and the host collects the output of the `publish` terminal node.

Read the reactor metrics:

```bash
curl -s http://127.0.0.1:8080/metrics | grep -E 'cloacina_reactor'
```

## Step 4: The bound-subscriber guard

Now delete the publisher *first*:

```bash
cloacinactl package delete <publisher-id> --tenant acme --force
```

The reconciler does not unload the reactor. The server log shows an error similar to this:

```text
package 'pricing-publisher' owns reactor 'PriceReactor' which has bound subscribers from another package:
reactor 'PriceReactor' has 1 bound subscriber(s): ["price_consumer"]; unload subscribers first
```

This is the bound-subscriber guard. If the reactor stopped while the graph of the subscriber still depends on it,
the subscriber would have no upstream.

The correct unload order is **subscribers first**, then the publisher:

```bash
cloacinactl package delete <subscriber-id> --tenant acme --force
cloacinactl package delete <publisher-id> --tenant acme --force
```

The reconciler does **not** unload the subscribers for you. It shows the refusal, so that an operator can decide.

## Where to go next

- [Safely Unload a Package](../../../how-to/service/safely-unload-a-package/):
  the full unload order, and recovery after a partial unload.
- [Reactor Lifecycle](../../../explanation/service/reconciler-pipeline/):
  how a reactor stops in the scheduler and in the Runtime.
