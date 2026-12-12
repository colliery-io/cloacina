---
title: "04 — Packaging a Computation Graph"
description: "Author a computation graph package, upload it to the server, and watch it compile and load"
sidebar:
  order: 14
---

In this tutorial, you take a computation graph from Rust source code to a running graph in the Cloacina server.
You write it from the standard scaffold and pack it into a `.cloacina` source archive.
Then you upload it through the REST API, and make sure that the compiler builds it and the reconciler loads it.

## Prerequisites

- You completed the embedded tutorial [10 — Your First Computation Graph](../../embed/10-computation-graph/).
- A Cloacina server that you can reach, **with a `cloacina-compiler` service on the same database**.
  Without a compiler, packages stay `pending`. See [03 — Packaged Workflows](../03-packaged-workflows/).
- A valid API key: the bootstrap key, or a key that you made with the key endpoints.
- A Rust toolchain (`rustc`, `cargo`).
- `curl` in your shell.

## Background: how packaged graphs work

After the upload, the `cloacina-compiler` service builds the package. Then the reconciler of the server loads it, and the accumulators and the reactor of the graph start to accept events.
See [the reconciler](../../../explanation/service/reconciler-pipeline/).
Your plugin contains only the computation logic.

## Step 1: Scaffold the package

```bash
cloacinactl package new my-price-signal --lang rust --kind graph
cd my-price-signal
```

This command writes `Cargo.toml`, `package.toml` and `src/lib.rs`.

## Step 2: The `package.toml` manifest

The manifest of the scaffold identifies the package and declares how the graph fires:

```toml
[package]
name = "my-price-signal"
version = "0.1.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "rust"
graph_name = "my_price_signal"
description = "my-price-signal computation graph"
reaction_mode = "when_any"
input_strategy = "latest"
```

The `[metadata]` fields for computation graph packages:

| Field | Required | Meaning |
|---|---|---|
| `graph_name` | Yes | The identifier of the graph |
| `language` | Yes | `"rust"`. It tells the compiler how to build the package |
| `description` | No | A description of the package for people |
| `reaction_mode` | No | Firing criteria: `"when_any"` or `"when_all"` |
| `input_strategy` | No | `"latest"` or `"sequential"` |

Cloacina rejects `package_type` and `[[triggers]]` in `[metadata]`. The macros in the source declare the triggers.

## Step 3: The `Cargo.toml`

The `Cargo.toml` of the scaffold has only dependencies. For a graph package (`--kind graph`), it also has two graph crates.
They are `cloacina-macros` for the graph and reactor attribute macros, and `cloacina-computation-graph` for the runtime types.

```toml
[package]
name = "my-price-signal"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-computation-graph = "0.14"
cloacina-macros = "0.14"
cloacina-workflow = { version = "0.14", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.14"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

The file has no build settings: the compiler adds them, as in [03 — Packaged Workflows](../03-packaged-workflows/).

## Step 4: Write `src/lib.rs`

Replace the example of the scaffold with a small graph. One `orderbook` accumulator sends data to the entry node `compute_signal`.
The graph returns a terminal output from `emit`.

```rust
use serde::{Deserialize, Serialize};

cloacina_workflow_plugin::package!();

/// Input from the orderbook accumulator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBook {
    pub best_bid: f64,
    pub best_ask: f64,
}

/// Terminal output of the graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceSignal {
    pub mid_price: f64,
    pub spread: f64,
}

#[cloacina_macros::reactor(
    name = "price_signal_rx",
    accumulators = [orderbook],
    criteria = when_any(orderbook),
)]
pub struct PriceSignalReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("price_signal_rx"),
    graph = {
        compute_signal(orderbook) -> emit,
    }
)]
pub mod price_signal {
    use super::*;

    /// Entry node: receives an order book snapshot and computes the mid-price.
    pub async fn compute_signal(orderbook: Option<&OrderBook>) -> PriceSignal {
        match orderbook {
            Some(ob) => PriceSignal {
                mid_price: (ob.best_bid + ob.best_ask) / 2.0,
                spread: ob.best_ask - ob.best_bid,
            },
            None => PriceSignal {
                mid_price: 0.0,
                spread: 0.0,
            },
        }
    }

    /// Terminal node: receives the computed signal and logs it.
    pub async fn emit(signal: &PriceSignal) -> String {
        format!(
            "mid={:.4} spread={:.4}",
            signal.mid_price, signal.spread
        )
    }
}
```

The topology `compute_signal(orderbook) -> emit` means:

- `compute_signal` is an **entry node**. It reads from the `orderbook` accumulator, and receives `Option<&OrderBook>`.
- `emit` is a **terminal node**. It receives the output of `compute_signal`. Its return value is the final output of the graph.
- The reactor fires when the `orderbook` accumulator sends a new value (`when_any`).

Change `package.toml` to `graph_name = "price_signal"`, so that it is the same as the module name.

## Step 5: Check it compiles locally (optional)

```bash
cloacinactl package build .
```

This command runs a plain `cargo build` to find errors before the upload. It does not make a shared library.

## Step 6: Validate and pack

```bash
cd ..
cloacinactl package validate my-price-signal
cloacinactl package pack my-price-signal
# my-price-signal-0.1.0.cloacina
```

`pack` makes the `.cloacina` source archive in the current directory.

## Step 7: Upload the package

Set the base URL of your server and your API key:

```bash
BASE_URL="http://localhost:8080"
API_KEY="clk_your_bootstrap_or_api_key_here"
```

Upload the archive as a multipart form. The name of the multipart field **must** be `file`:

```bash
curl -s -w "\nHTTP %{http_code}\n" \
  -X POST "${BASE_URL}/v1/tenants/public/workflows" \
  -H "Authorization: Bearer ${API_KEY}" \
  -F "file=@my-price-signal-0.1.0.cloacina;type=application/octet-stream"
```

The response is HTTP 201, with the `package_id`. The CLI command for the same upload is `cloacinactl package upload my-price-signal-0.1.0.cloacina --tenant public`.

## Step 8: Wait for the compile and load

The first Rust compile of a new package usually takes 60–120 seconds.
To see the progress of the compiler, run `cloacinactl compiler status`.

Read the graph health endpoint until your graph is in the list:

```bash
curl -s "${BASE_URL}/v1/health/graphs" -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

While the compiler builds the package, the list is empty. When the reconciler has loaded the graph, the list has it:

```json
{"items": [{"name": "price_signal", "health": {"state": "running"}, "accumulators": ["orderbook"], "paused": false}], "total": 1}
```

## Step 9: Check accumulator health

```bash
curl -s "${BASE_URL}/v1/health/accumulators" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

Expected (abridged):

```json
{
  "items": [
    {
      "name": "orderbook",
      "state": "socket_only",
      "reactor": "price_signal_rx"
    }
  ],
  "total": 1
}
```

The `state` of an accumulator with no source, as here, is `"socket_only"`. It is healthy, because its ingest endpoint is up.
An accumulator with a source shows `"live"` when it has a connection to its source.
If the accumulator is healthy and the graph is `"running"`, your packaged computation graph is ready to receive events.
For all the states, see [Monitoring Computation Graph Health](../../../how-to/computation-graphs/computation-graph-health/).

## Troubleshooting

**HTTP 400 on upload**: The archive is not correct. Make it again with `cloacinactl package pack`, and make sure that `package.toml` is at the root of the archive.

**Package stays `pending`**: No `cloacina-compiler` service runs on the database of the server. Start one with `cloacinactl compiler start --database-url ...`.

**Graph does not appear in `/v1/health/graphs`**: Read the logs of the compiler and the server, and look for `cargo build` errors.
The most usual cause is different versions in `Cargo.toml`. Make sure that `cloacina-workflow`, `cloacina-workflow-plugin`, `cloacina-macros` and `cloacina-computation-graph` use the same version.

**Accumulator shows a bad state**: The accumulator task stopped. Usually, it could not deserialize the first event.
Make sure that the event payload that you send has the boundary type (`OrderBook` in this example).

---

## Next steps

You deployed your graph, and it runs. Next, send events to it:

- [**Tutorial 05: WebSocket Event Injection**](../05-websocket-events/): send events to the `orderbook` accumulator through a WebSocket connection
- [**Tutorial 06: Kafka-Sourced Computation Graphs**](../06-kafka-stream/): send events to accumulators from a Kafka topic, not from a WebSocket
