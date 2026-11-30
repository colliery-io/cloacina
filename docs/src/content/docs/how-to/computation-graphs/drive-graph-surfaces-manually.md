---
title: "Manually Driving Graph Surfaces"
description: "How to fire a reactor and inject accumulator events by hand for operations, testing, and incident recovery — via the HTTP API and cloacinactl — and how to discover a surface's typed input slots first."
sidebar:
  order: 25
---

This guide shows how an operator controls a computation graph by hand. You can fire a reactor and inject an event into an accumulator. You use the HTTP API of the server or the `cloacinactl` commands. The guide also shows how to find the typed input slots of a surface, so that you know which JSON to send.

Use these controls for operations, not for the normal data path. For example, test a graph from end to end, replay a known input during an incident, or fire a reactor whose source has stopped. The server writes an audit event for each manual fire and each inject (see [Auditing](#auditing)).

## Prerequisites

- A server that runs (see [Deploying the API Server](../../service/deploying-the-api-server/)).
- A valid API key in `API_KEY`, or a `cloacinactl` profile (see [Use CLI profiles](../../service/use-cli-profiles/)).
- The name of the reactor or the accumulator. To list them, use the health endpoints in [Monitoring Computation Graph Health](../computation-graph-health/).

## Send typed JSON, not raw bytes

Each endpoint on this page takes typed JSON. The server encodes the JSON into the boundary wire format. You never make the raw `Vec<u8>` boundary frames yourself. Send the value as your domain has it: an object, a number or a string. If the surface declares an interface, the server first validates the value against it.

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

```json
{
  "kind": "reactor",
  "name": "market_pipeline_reactor",
  "slots": [
    { "source": "orderbook", "...": "..." }
  ]
}
```

An empty `slots` array means that the surface has no declared types. The server then has no schema, so it accepts the input as you send it. A `slots` array with entries gives the typed forms of the web UI and the validation on the server.

The slots come from the packages of your key's tenant. Two tenants can each have a reactor or an accumulator of the same name. Each key sees the slots of its own tenant. The server checks the input of each key against those slots. A platform admin key sees the slots of the tenant that has the name. When more than one tenant has the name, an admin key gets an empty `slots` array.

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

With `cloacinactl`, give `--input SOURCE=JSON` one time for each source. The flag is required:

```sh
cloacinactl --profile prod reactor fire market_pipeline_reactor \
  --input 'orderbook={"bid":100.5,"ask":100.7}'
```

The response lists the sources that the server put in the cache:

```json
{
  "reactor": "market_pipeline_reactor",
  "mode": "fire_with",
  "sources_injected": ["orderbook"]
}
```

The endpoint returns these errors:

| Status | Code | Cause |
|---|---|---|
| `400 Bad Request` | `reactor_input_invalid` | An input does not agree with the interface of the reactor |
| `400 Bad Request` | `empty_inputs` | The mode is `fire_with` and `inputs` is empty |
| `403 Forbidden` | `reactor_op_denied` | The API key cannot do this operation on the reactor |
| `404 Not Found` | `reactor_not_found` | The reactor is not registered, or its command channel is closed |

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

The response gives the number of receivers that got the event:

```json
{
  "accumulator": "orderbook",
  "delivered": 1
}
```

If the event does not agree with the interface of the accumulator, the call returns `400 Bad Request` with the code `accumulator_input_invalid`. If the API key has no access to the accumulator, the call returns `403 Forbidden` with the code `accumulator_access_denied`. If the reactor of the accumulator runs on a different server replica, the server returns `307 Temporary Redirect` to the inject endpoint of that replica.

## Auditing

The server writes an audit log event for each manual fire and each inject. A reactor fire writes the event type `reactor.manual_fire`, with the mode and the sources. An accumulator inject writes `accumulator.manual_inject`, with the `delivered` count. Both events have `operator_injected = true`. Use this field to separate operator actions from the firings that real sources cause.

## Quick reference

| Action | HTTP | `cloacinactl` |
|---|---|---|
| Find the reactor slots | `GET /v1/health/reactors/{name}/interface` | — |
| Find the accumulator slot | `GET /v1/health/accumulators/{name}/interface` | — |
| Fire with the current cache | `POST /v1/health/reactors/{name}/fire` `{"mode":"force_fire"}` | `reactor force-fire <name>` |
| Fire with a new cache | `POST /v1/health/reactors/{name}/fire` `{"mode":"fire_with","inputs":{…}}` | `reactor fire <name> --input SOURCE=JSON` |
| Inject an accumulator event | `POST /v1/health/accumulators/{name}/inject` `{"event":{…}}` | `accumulator inject <name> --event JSON` |

## Related

- [Monitoring Computation Graph Health](../computation-graph-health/): list and inspect the surfaces that you can control
- [Reactor](../../../explanation/primitives/computation-graphs/reactor/) · [Accumulator](../../../explanation/primitives/computation-graphs/accumulator/) · [Boundary event](../../../explanation/primitives/computation-graphs/boundary/)
- [Triggering Workflows from Reactor Firings](../reactor-triggered-workflows/)
