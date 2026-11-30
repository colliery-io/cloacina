---
title: "05 — WebSocket Event Injection"
description: "Push events into a running computation graph accumulator over a WebSocket connection"
sidebar:
  order: 15
---

In this tutorial, you send events to the `orderbook` accumulator of the `price_signal` graph from [Tutorial 04](../04-packaging/).
The events go through a WebSocket connection to the accumulator endpoint `/v1/ws/accumulator/{name}`.
When the events satisfy the firing criteria of the reactor, the computation graph fires.

## Prerequisites

- You completed tutorial 04. The server runs the `price_signal` graph.
- An API key with the role `write` or `admin`.
- [`websocat`](https://github.com/vi/websocat). To install it, run `cargo install websocat`.
- `curl`, for health checks.

## Background: the accumulator WebSocket endpoint

Each loaded accumulator is reachable at `GET /v1/ws/accumulator/{name}`.
The server sends each incoming frame to all accumulators with that name.

The server checks the credential on the HTTP upgrade request. A client that is not a browser sends its API key in the `Authorization: Bearer` header.
A browser cannot set this header, so it uses a single-use ticket from `POST /v1/auth/ws-ticket` in `?token=<ticket>`.
For the full rules, see [WebSocket Protocol](../../../reference/websocket-protocol/).

The server accepts only **binary** frames on the accumulator endpoint. It ignores a text frame.
The payload is a JSON event in the shape of the boundary type that the graph declares.

## Step 1: Confirm the graph is ready

```bash
BASE_URL="http://localhost:8080"
API_KEY="clk_your_api_key_here"

curl -s "${BASE_URL}/v1/health/accumulators" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

The list must have `orderbook`, with the `state` `socket_only` or `live`. If it does not, go back to tutorial 04.

## Step 2: Send one event

Send one event as a binary frame (`-b`):

```bash
echo '{"best_bid": 100.10, "best_ask": 100.15}' | \
  websocat -b -H "Authorization: Bearer ${API_KEY}" \
  "ws://localhost:8080/v1/ws/accumulator/orderbook"
```

## Step 3: Verify the graph fired

When the event arrives, the `price_signal_rx` reactor evaluates its `when_any` criteria.
`orderbook` is the only declared source, and it has a new value. Thus the reactor fires immediately.

```bash
curl -s "${BASE_URL}/v1/health/graphs/price_signal" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

The response has the live state of the graph and its `fires` counter.
If the counter stays at zero after your event, look for deserialization errors in the server log.
To see a record of each fire (inputs, outputs, duration, outcome), list the recent fires:

```bash
curl -s "${BASE_URL}/v1/health/reactors/price_signal_rx/fires" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

For the Prometheus metrics of reactors, see the [Metrics Catalog](../../../reference/metrics-catalog/).

:::caution[Type mismatch errors]
The payload must deserialize into the boundary type of your graph (`OrderBook` in tutorial 04).
If the JSON keys are not the same as the struct fields, deserialization fails and the graph does not fire.
Examine the field names: `best_bid` and `best_ask`.
:::

## Step 4: Keep one connection open

A new connection for each event costs much time. For a continuous feed, send many frames on one connection.
This command sends ten events each second for 30 seconds:

```bash
for i in $(seq 1 300); do
  echo '{"best_bid": 100.10, "best_ask": 100.15}'
  sleep 0.1
done | websocat -b -H "Authorization: Bearer ${API_KEY}" \
  "ws://localhost:8080/v1/ws/accumulator/orderbook"
```

## Step 5: Fire the reactor by hand

An operator can also send commands to a reactor, through the reactor WebSocket `GET /v1/ws/reactor/{name}`.
The commands are `force_fire`, `fire_with`, `get_state`, `pause` and `resume`.
For their messages, see [Reactor Endpoint Messages](../../../reference/websocket-protocol/#reactor-endpoint-messages).

The CLI sends `force_fire` for you:

```bash
cloacinactl reactor force-fire price_signal_rx
```

## Troubleshooting

**HTTP 401 on upgrade**: The credential is missing or not valid. A client that is not a browser sends the API key as `Authorization: Bearer ...`.
A browser client sends a ticket as `?token=<ticket>`.
The server rejects an API key in the query string. A ticket expires after 60 seconds, and the server uses it up on the first use.

**HTTP 403 on upgrade**: The key is valid, but it has no permission for this accumulator. A platform admin key has access to all accumulators.
A tenant API key can send only to the accumulators of its tenant.

**Close frame `4404` after the connection**: No registered accumulator has the name in the URL.
Compare the exact name (case-sensitive) with `/v1/health/accumulators`.

**`fires` stays at 0 after you send events**: The payload does not deserialize, or the client sent text frames.
Make sure that the JSON keys are the same as the Rust struct field names that `serde` uses (by default, the snake_case field names).

## Next steps

- [**Tutorial 06: Kafka-Sourced Computation Graphs**](../06-kafka-stream/): declare a `stream` accumulator, so that the graph reads events from a Kafka topic without an external producer
