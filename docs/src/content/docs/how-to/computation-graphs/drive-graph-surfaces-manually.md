---
title: "Manually Driving Graph Surfaces"
description: "How to fire a reactor and inject accumulator events by hand for operations, testing, and incident recovery — via the HTTP API and cloacinactl — and how to discover a surface's typed input slots first."
sidebar:
  order: 25
---

This guide shows how an operator fires a reactor or injects an accumulator event by hand. Use the HTTP API of the server or `cloacinactl`. Use these controls for operations: an end-to-end test, a replay during an incident, or a reactor whose source has stopped. The server writes an audit event for each manual fire and each inject (see [Auditing](#auditing)).

You need an API key in `API_KEY` or a `cloacinactl` profile. You also need the name of the reactor or the accumulator ([Monitoring Computation Graph Health](../computation-graph-health/) lists them).

## Send typed JSON, not raw bytes

Each endpoint on this page takes typed JSON: an object, a number or a string. The server encodes the JSON into the boundary wire format. If the surface declares an interface, the server first validates the value against it.

## Find the typed slots first

Before you fire or inject, ask the surface which inputs it declares. Both endpoints return a `DeclaredSurface`. Its `slots` give the typed inputs that the server accepts and validates.

```bash
# Reactor: the input slot of each source, for a fire_with
curl -s http://localhost:8080/v1/health/reactors/market_pipeline_reactor/interface \
  -H "Authorization: Bearer $API_KEY" | jq

# Accumulator: the one event slot, for an inject
curl -s http://localhost:8080/v1/health/accumulators/orderbook/interface \
  -H "Authorization: Bearer $API_KEY" | jq
```

An empty `slots` array means that the surface has no declared types. The server then has no schema, so it accepts the input as you send it. A `slots` array with entries gives the typed forms of the web UI and the validation on the server.

Each key sees the slots of the packages of its own tenant, and the server checks the input against them. When more than one tenant has a surface of that name, a platform admin key gets an empty `slots` array.

## Fire a reactor

A manual fire replaces the full cache. It has no partial or merge mode. There are two modes:

- **`force_fire`**: fire the graph with the current cache of the reactor, with no change. Send no inputs.
- **`fire_with`**: replace the full input cache with the inputs that you give, then fire. A source that is not in your inputs is not in the cache for this fire. The server does not merge your inputs with the old cache.

### `force_fire` (use the current cache)

```bash
curl -s -X POST http://localhost:8080/v1/health/reactors/market_pipeline_reactor/fire \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"mode": "force_fire"}' | jq
```

```sh
cloacinactl --profile prod reactor force-fire market_pipeline_reactor
```

### `fire_with` (replace the cache, then fire)

The `inputs` object maps each source name to a typed JSON value. The server validates each value against the slot of its source.

```bash
curl -s -X POST http://localhost:8080/v1/health/reactors/market_pipeline_reactor/fire \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
        "mode": "fire_with",
        "inputs": {
          "orderbook": {"bid": 100.5, "ask": 100.7}
        }
      }' | jq
```

With `cloacinactl`, give the required flag `--input SOURCE=JSON` one time for each source:

```sh
cloacinactl --profile prod reactor fire market_pipeline_reactor \
  --input 'orderbook={"bid":100.5,"ask":100.7}'
```

The response lists the sources that the server put in the cache, in `sources_injected`.

If an input does not agree with the interface of the reactor, the call returns `400 Bad Request` with the code `reactor_input_invalid`. The other error codes are in the [HTTP API reference](../../../reference/http-api/).

On a server without single trust, the reactor runs on an agent, and the fire is a packet for its owner agent. The response says that the server has sent the fire. A reactor with no owner (`unassigned`) fires when an agent takes it.

## Inject an accumulator event

An inject sends one event into an accumulator, as if the event came from the real source. The accumulator processes the event, and each boundary that it emits goes to its reactor.

```bash
curl -s -X POST http://localhost:8080/v1/health/accumulators/orderbook/inject \
  -H "Authorization: Bearer $API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"event": {"symbol": "ABC", "price": 42.0}}' | jq
```

```sh
cloacinactl --profile prod accumulator inject orderbook \
  --event '{"symbol":"ABC","price":42.0}'
```

If the value of `--event` is not valid JSON, `cloacinactl` sends it as a JSON string.

The response gives the number of receivers that got the event, in `delivered`.

If the event does not agree with the interface of the accumulator, the call returns `400 Bad Request` with the code `accumulator_input_invalid`. If the API key has no access to the accumulator, the call returns `403 Forbidden` with the code `accumulator_access_denied`.

On a server without single trust, the event is a packet for the owner agent of the reactor, and any replica takes it. `delivered` is `1` when the reactor has an owner, and `0` when it has none. With no owner, the event waits and goes to the agent that takes the reactor. The agent acks the event only after the server has stored a checkpoint that covers it.

On every server, an event over `--reactor-value-max-bytes` (8 KiB by default) gets `413` with the code `accumulator_event_too_large`: send a pointer to large data.

With `--single-trust`, if the accumulator is full because its reactor is behind, the call waits for room for at most 5 seconds. Then it returns `503 Service Unavailable` with the code `accumulator_full`, and the server did not take the event. Send the event again later.

With `--single-trust`, if the reactor of the accumulator runs on a different server replica, the server returns `307 Temporary Redirect` to the inject endpoint of that replica.

## Auditing

The server writes an audit log event for each manual fire and each inject. A reactor fire writes the event type `reactor.manual_fire`, with the mode and the sources. An accumulator inject writes `accumulator.manual_inject`, with the `delivered` count. Both events have `operator_injected = true`. Use this field to separate operator actions from the firings that real sources cause.

## Related

- [Reactor](../../../explanation/primitives/computation-graphs/reactor/) · [Accumulator](../../../explanation/primitives/computation-graphs/accumulator/) · [Boundary event](../../../explanation/primitives/computation-graphs/accumulator/)
