---
title: "04 — Packaging a Computation Graph"
description: "Author a computation graph package, upload it to the server, and watch it compile and load"
sidebar:
  order: 14
---

In this tutorial, you take a computation graph from Rust source code to a running graph in the Cloacina server.
You write it from the standard scaffold and pack it into a `.cloacina` source archive.
Then you upload it through the REST API, and make sure that the compiler builds it and the reconciler loads it.

## What you learn

- The directory layout and the `package.toml` fields of a computation graph package
- How to write a small graph with one accumulator and `#[computation_graph]`
- How to pack the source into a `.cloacina` archive and upload it with `POST /v1/tenants/public/workflows`
- How to poll the health endpoints to make sure that the graph is live

## Prerequisites

- You completed the embedded tutorial [10 — Your First Computation Graph](../../embed/10-computation-graph/).
- A Cloacina server that you can reach, **with a `cloacina-compiler` service on the same database**.
  Without a compiler, packages stay `pending`. See [03 — Packaged Workflows](../03-packaged-workflows/).
- A valid API key: the bootstrap key, or a key that you made with the key endpoints.
- A Rust toolchain (`rustc`, `cargo`).
- `curl` in your shell.

## Time estimate

20–30 minutes. Most of this time is the first Rust compile.

---

## Background: how packaged graphs work

A `.cloacina` package is a **source archive** (tar + bzip2). After the upload, the separate `cloacina-compiler` service claims the pending package.
It compiles the crate to a shared library and writes the result back to the database.
Then the reconciler of the server loads the package. The `ComputationGraphScheduler` registers the accumulators and the reactor of the graph, and they start to accept events.

The important difference from a packaged workflow: the graph plugin has FFI (foreign function interface) methods that execute the graph.
They receive a serialized snapshot of the input cache and return the outputs of the terminal nodes.
The host server owns all accumulator channels and the reactor loop. Your plugin contains only the computation logic.

---

## Step 1: Scaffold the package

```bash
cloacinactl package new my-price-signal --lang rust --kind graph
cd my-price-signal
```

This command writes the standard layout of a graph package:

```
my-price-signal/
├── Cargo.toml
├── package.toml
└── src/
    └── lib.rs
```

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

**Note**: Earlier versions accepted `package_type = ["computation_graph"]` and `[[triggers]]` sections in `[metadata]`.
Cloacina now rejects both. The compiled plugin reports the kind of the package through FFI metadata, and the macros in the source declare the triggers.

## Step 3: The `Cargo.toml`

The `Cargo.toml` of the scaffold has only dependencies. For a graph package (`--kind graph`), it also has two graph crates.
They are `cloacina-macros` for the graph and reactor attribute macros, and `cloacina-computation-graph` for the runtime types.

```toml
[package]
name = "my-price-signal"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-computation-graph = "0.12"
cloacina-macros = "0.12"
cloacina-workflow = { version = "0.12", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.12"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

:::caution[No build settings: the compiler adds them]
The file has no `[lib] crate-type`, no `[features]` section and no `build.rs`.
At build time, the `cloacina-compiler` service adds `crate-type = ["cdylib", "rlib"]` and the `packaged` feature.
Older documents showed graph packages that declared these settings and a `cloacina-build` build-dependency. Packages do not use that model now.
:::

## Step 4: Write `src/lib.rs`

Replace the example of the scaffold with a small graph. One `orderbook` accumulator sends data to the entry node `compute_signal`.
The graph returns a terminal output from `emit`.

```rust
use serde::{Deserialize, Serialize};

// One invocation per package — emits the FFI plugin shell the server
// loads at runtime.
cloacina_workflow_plugin::package!();

// --- Boundary types ---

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

// --- Reactor: publishes the orderbook accumulator ---

#[cloacina_macros::reactor(
    name = "price_signal_rx",
    accumulators = [orderbook],
    criteria = when_any(orderbook),
)]
pub struct PriceSignalReactor;

// --- Computation graph (reactor-bound) ---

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
The compiler service makes the cdylib after the upload, because it adds the crate-type at build time.

## Step 6: Validate and pack

```bash
cd ..
cloacinactl package validate my-price-signal
cloacinactl package pack my-price-signal
# my-price-signal-0.1.0.cloacina
```

`pack` makes the `.cloacina` source archive in the current directory, with the layout that the server expects. You do not need to run `tar`.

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

Expected response (HTTP 201):

```json
{
  "package_id": "a1b2c3d4-...",
  "tenant_id": "public"
}
```

The CLI command for the same upload is `cloacinactl package upload my-price-signal-0.1.0.cloacina --tenant public`.

The server writes the package row with `build_status = pending`. Then the compiler service claims it.

## Step 8: Wait for the compile and load

The first Rust compile of a new package usually takes 60–120 seconds.
The compiler service claims the pending row, adds the build settings, runs the cargo build and writes back the result.
Then the reconciler of the server loads the shared library.

To see the progress of the compiler, run this command:

```bash
cloacinactl compiler status
```

Poll the graph health endpoint until your graph is in the list:

```bash
# Poll every 5 seconds for up to 2 minutes
for i in $(seq 1 24); do
  echo "--- attempt $i ---"
  curl -s "${BASE_URL}/v1/health/graphs" \
    -H "Authorization: Bearer ${API_KEY}" | \
    python3 -m json.tool
  sleep 5
done
```

While the compiler builds the package, the list is empty:

```json
{ "items": [], "total": 0 }
```

When the reconciler has loaded the graph, the list has it:

```json
{
  "items": [
    {
      "name": "price_signal",
      "health": { "state": "running" },
      "accumulators": ["orderbook"],
      "paused": false
    }
  ],
  "total": 1
}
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

---

## How your package gets compiled and loaded

When you upload a `.cloacina` source package, these steps occur:

1. The server stores the package in `workflow_packages` with `build_status = pending`.
2. The `cloacina-compiler` service claims the row. The compiler is a separate process that polls the same database.
   It extracts the source, adds the cdylib crate-type and the `packaged` feature, and runs the cargo build.
3. If the build is successful, the compiler writes back the shared library and the metadata document, and sets `build_status` to `success`.
4. The registry reconciler of the server finds the built package. It changes the graph metadata into a `ComputationGraphDeclaration`,
   and calls `ComputationGraphScheduler::load_graph()`. This starts the accumulator tasks and the reactor loop.

The fidius FFI boundary always uses **bincode** for serialized values. Debug and release builds use the same format.

---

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
