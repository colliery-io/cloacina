---
title: "06 — Kafka-Sourced Computation Graphs"
description: "Declare stream accumulators that consume from Kafka topics — no external producer needed"
sidebar:
  order: 16
---

In the earlier tutorials, an external process sent events through a WebSocket.
In this tutorial, you declare a **stream accumulator** in `package.toml`. Then the accumulator reads events from a Kafka topic.
When the graph loads, the accumulator connects to Kafka and reads messages. You do not change application code.

## What you learn

- The `[[metadata.accumulators]]` configuration block in `package.toml`
- How to set `CLOACINA_VAR_KAFKA_BROKER`, so that the accumulator knows where to connect
- How to start Kafka locally with `docker compose`
- How to create topics and send test messages with `kafka-console-producer.sh`
- How to make sure that the graph fires after Kafka messages arrive

## Prerequisites

- You completed tutorial 04. You know how to package and upload a computation graph.
- Docker and Docker Compose.
- `curl` and `python3`.

You do not need a special server build. The Kafka client is in the
`cloacina-provider-kafka` constructor provider that your package includes, not in the server.

:::caution[This package needs single trust]
The Kafka provider is a native library. It runs in the process that runs the accumulator.
A server without single trust runs no tenant code, so it refuses a package with a native stream provider.
Start the server with `--single-trust`, as in [tutorial 01](../01-deploy-a-server/).
:::

## Time estimate

30–40 minutes

---

## Background

A **stream accumulator** sends events to the reactor in the same way as a WebSocket accumulator.
The difference is that a Kafka reader in the background puts the messages into the channel.
For how accumulators keep and send events, see [Accumulator](../../../explanation/primitives/computation-graphs/accumulator/).

---

## Step 1: Start Kafka

The Cloacina development environment has Kafka (Apache Kafka 3.9.0 in KRaft mode, without ZooKeeper). Start it:

```bash
# From the Cloacina repository root
docker compose -f .angreal/docker-compose.yaml up -d kafka
```

Wait until the health check passes:

```bash
docker compose -f .angreal/docker-compose.yaml ps
```

The output shows `cloacina-kafka` with the status `healthy`. At the first start, this usually takes 20–30 seconds.

Make sure that Kafka accepts connections:

```bash
docker exec cloacina-kafka \
  /opt/kafka/bin/kafka-broker-api-versions.sh \
  --bootstrap-server localhost:9092
```

If the output is a list of API versions, Kafka is ready.

## Step 2: Create the Kafka topic

```bash
docker exec cloacina-kafka \
  /opt/kafka/bin/kafka-topics.sh \
  --bootstrap-server localhost:9092 \
  --create \
  --topic price.orderbook \
  --partitions 1 \
  --replication-factor 1 \
  --if-not-exists
```

Expected output:
```
Created topic price.orderbook.
```

## Step 3: Set CLOACINA_VAR_KAFKA_BROKER

The server finds broker URLs through `CLOACINA_VAR_` environment variables.
The `broker` config key of the accumulator names the variable. `{{ KAFKA_BROKER }}` reads `CLOACINA_VAR_KAFKA_BROKER`.
Set the variable in the environment of the server, before you start it:

```bash
export CLOACINA_VAR_KAFKA_BROKER="localhost:9092"
```

If the server runs as a system service, add the variable to the environment file of the service.
Set the variable before the graph loads. A change after the load has no effect on accumulator tasks that run.

## Step 4: Write `package.toml` with a stream accumulator

Make a new project directory:

```bash
mkdir kafka-price-signal
cd kafka-price-signal
```

Write `package.toml`:

```toml
[package]
name = "kafka-price-signal"
version = "0.1.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
graph_name = "kafka_price_signal"
language = "rust"
description = "Price signal graph driven by a Kafka topic"

[[metadata.accumulators]]
name = "orderbook"
accumulator_type = "stream"

[metadata.accumulators.config]
provider = "cloacina-provider-kafka"
constructor = "kafka_source"
broker = "{{ KAFKA_BROKER }}"
topic = "price.orderbook"
group = "kafka-price-signal-group"

[metadata.providers]
cloacina-provider-kafka = "0.1"
```

The source of a `stream` accumulator is a **constructor provider** that the package includes.
The Kafka client is in `cloacina-provider-kafka`, not in the server.
See [Consume a Constructor Provider](../../../how-to/constructors/consume-a-provider/).
The `[[metadata.accumulators]]` array table declares each accumulator. The fields are:

| Field | Required | Meaning |
|---|---|---|
| `name` | Yes | Must match the accumulator name in the graph macro |
| `accumulator_type` | No | `"passthrough"` (the default, WebSocket), `"stream"` (from a provider), `"batch"`, `"polling"` or `"state"` |
| `config.provider` | Yes (stream) | The bundled provider that gives the source. Declare it in `[metadata.providers]` |
| `config.constructor` | Yes (stream) | The member of the provider to make (`kafka_source`) |
| `config.broker` | Yes (stream) | The broker URL, or a `{{ VAR }}` template that reads `CLOACINA_VAR_{VAR}` |
| `config.topic` | Yes (stream) | The Kafka topic to read from |
| `config.group` | Yes (stream) | Consumer group ID |

:::note[Multiple accumulators]
A graph can have `passthrough` and `stream` accumulators together. For example, one accumulator can receive events from a WebSocket,
and a different accumulator can read from a Kafka topic. Add a `[[metadata.accumulators]]` block for each accumulator.
:::

## Step 5: Write `Cargo.toml`

```toml
[package]
name = "kafka-price-signal"
version = "0.1.0"
edition = "2024"

[dependencies]
cloacina-workflow = { version = "0.12", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.12"
cloacina-macros = "0.12"
cloacina-computation-graph = "0.12"
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
```

The file has no `[lib] crate-type`, no `[features]` section and no `build.rs`.
At build time, the `cloacina-compiler` service adds the cdylib crate-type and the `packaged` feature.
See [03 — Packaged Workflows](../03-packaged-workflows/).

## Step 6: Write `src/lib.rs`

This is the simplest pattern. The accumulator deserializes each Kafka message and sends it to the reactor.
The reactor fires on each message, because its criteria are `when_any(orderbook)`.

```rust
use serde::{Deserialize, Serialize};

// One invocation per package — emits the FFI plugin shell.
cloacina_workflow_plugin::package!();

/// Each Kafka message must be a JSON object matching this struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBook {
    pub best_bid: f64,
    pub best_ask: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceSignal {
    pub mid_price: f64,
    pub spread: f64,
    pub spread_bps: f64,
}

#[cloacina_macros::reactor(
    name = "kafka_price_signal_reactor",
    accumulators = [orderbook],
    criteria = when_any(orderbook),
)]
pub struct KafkaPriceSignalReactor;

#[cloacina_macros::computation_graph(
    trigger = reactor("kafka_price_signal_reactor"),
    graph = {
        compute(orderbook) -> emit,
    }
)]
pub mod kafka_price_signal {
    use super::*;

    pub async fn compute(orderbook: Option<&OrderBook>) -> PriceSignal {
        match orderbook {
            Some(ob) => {
                let mid = (ob.best_bid + ob.best_ask) / 2.0;
                let spread = ob.best_ask - ob.best_bid;
                PriceSignal {
                    mid_price: mid,
                    spread,
                    spread_bps: (spread / mid) * 10_000.0,
                }
            }
            None => PriceSignal {
                mid_price: 0.0,
                spread: 0.0,
                spread_bps: 0.0,
            },
        }
    }

    pub async fn emit(signal: &PriceSignal) -> String {
        format!(
            "mid={:.4} spread={:.4} ({:.2} bps)",
            signal.mid_price, signal.spread, signal.spread_bps
        )
    }
}
```

## Step 7: Package and upload

```bash
cd ..
cloacinactl package validate kafka-price-signal
cloacinactl package pack kafka-price-signal
# kafka-price-signal-0.1.0.cloacina

BASE_URL="http://localhost:8080"
API_KEY="clk_your_api_key_here"

curl -s -w "\nHTTP %{http_code}\n" \
  -X POST "${BASE_URL}/v1/tenants/public/workflows" \
  -H "Authorization: Bearer ${API_KEY}" \
  -F "file=@kafka-price-signal-0.1.0.cloacina;type=application/octet-stream"
```

Wait for the compile. The first build takes 60–120 seconds:

```bash
for i in $(seq 1 30); do
  result=$(curl -s "${BASE_URL}/v1/health/graphs" \
    -H "Authorization: Bearer ${API_KEY}")
  if echo "$result" | python3 -c "import sys,json; d=json.load(sys.stdin); exit(0 if any(r['name']=='kafka_price_signal' for r in d['items']) else 1)" 2>/dev/null; then
    echo "Graph loaded!"
    echo "$result" | python3 -m json.tool
    break
  fi
  echo "Waiting... ($i/30)"
  sleep 5
done
```

## Step 8: Produce messages and verify the graph fires

Use `kafka-console-producer.sh` in the container to send a test event. Each line is one Kafka message.

```bash
echo '{"best_bid": 100.10, "best_ask": 100.15}' | \
  docker exec -i cloacina-kafka \
  /opt/kafka/bin/kafka-console-producer.sh \
  --bootstrap-server localhost:9092 \
  --topic price.orderbook
```

Wait a short time, and then make sure that the reactor fired:

```bash
curl -s "${BASE_URL}/v1/health/graphs/kafka_price_signal" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

Expected:

```json
{
  "name": "kafka_price_signal",
  "health": {
    "state": "running"
  },
  "accumulators": ["orderbook"],
  "paused": false,
  "fires": 1,
  "last_fired_at": "2026-08-01T12:34:56Z"
}
```

The `fires` counter increases on each fire of the graph. To see a record of each fire (inputs, outputs, duration), list the recent fires of the reactor:

```sh
curl -s "${BASE_URL}/v1/health/reactors/kafka_price_signal_reactor/fires" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

Send more messages, and watch the counter increase:

```bash
for i in $(seq 1 10); do
  bid=$(python3 -c "import random; print(round(100 + random.uniform(-0.5, 0.5), 4))")
  ask=$(python3 -c "import random; b=${bid}; print(round(b + random.uniform(0.01, 0.20), 4))")
  echo "{\"best_bid\": ${bid}, \"best_ask\": ${ask}}" | \
    docker exec -i cloacina-kafka \
    /opt/kafka/bin/kafka-console-producer.sh \
    --bootstrap-server localhost:9092 \
    --topic price.orderbook
  sleep 0.5
done
```

---

## Variations

In this tutorial, each Kafka message fires the graph. Other accumulators can batch events, remove duplicates or combine sources before the graph fires.
Select one for the meaning of your events. See [Choosing Accumulator Types](../../../how-to/computation-graphs/accumulator-types/).
For the primitive, its consumer-group offsets and its behavior on restart, see [Accumulator](../../../explanation/primitives/computation-graphs/accumulator/).

---

## Troubleshooting

**Accumulator shows a bad `state` and the graph does not fire**: The Kafka connection failed.
Look for `provider stream accumulator FAILED` or `kafka_source[...]: poll error` messages in the server log.
Make sure that `CLOACINA_VAR_KAFKA_BROKER` is correct and that the server process can reach the broker.
If the server runs in a container, `localhost:9092` is the container itself. Use the host name of Kafka on the Docker network, for example `cloacina-kafka:9092`.

**Kafka accepts the messages but the `fires` counter of the graph stays at 0**: The message payload is not JSON of your boundary type.
Read the messages with `kafka-console-consumer.sh`:

```bash
docker exec cloacina-kafka \
  /opt/kafka/bin/kafka-console-consumer.sh \
  --bootstrap-server localhost:9092 \
  --topic price.orderbook \
  --from-beginning \
  --max-messages 5
```

**`` stream accumulator declares no `provider` ``** error in the server log: the accumulator config has no `provider` and `constructor` keys.
Add them, and the `[metadata.providers]` declaration, as in step 4.
The Kafka support is in the bundled provider, not in the server. Thus no server feature flag turns it on.

**Topic does not exist**: the consumer of the provider logs a poll error and tries again. The stream stays alive.
The consumer reads the topic when the topic exists.

---

## Next steps

Next: [07 — Cross-Package Reactor Binding](../07-cross-package-binding/)
