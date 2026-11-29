---
title: "Monitoring Computation Graph Health"
description: "How to inspect accumulator and reactor health via the Cloacina API and the cloacinactl graph commands."
sidebar:
  order: 20
---

This guide shows how to monitor the health of computation graphs, accumulators and reactors on a server. You use the HTTP API of the server and the `cloacinactl graph` commands.

## Prerequisites

- A server that runs (see [Deploying the API Server](../../service/deploying-the-api-server/)).
- A valid API key in `API_KEY`, or a `cloacinactl` profile (see [Use CLI profiles](../../service/use-cli-profiles/)).
- At least one computation graph that the server has loaded.

## Health and readiness

The server has these health endpoints:

| Endpoint | Auth | Purpose |
|----------|------|---------|
| `GET /health` | None | Liveness: the server process is up. The body is `{"status": "ok", "version": "<release>"}` |
| `GET /ready` | None | Readiness: the database is reachable and the embedded Python runtime is usable |
| `GET /v1/health/accumulators` | Required | Status of each accumulator |
| `GET /v1/health/reactors` | Required | Status of each loaded reactor, also a reactor with no graph |
| `GET /v1/health/graphs` | Required | Status of each loaded graph and its reactor |
| `GET /v1/health/graphs/{name}` | Required | Status of one graph |

The health of a tenant workload does not change `/ready`. A crashed computation graph does not make `/ready` fail. To find a crashed graph, use `GET /v1/health/graphs`.

---

## Response envelope

Each list endpoint under `/v1/...` returns the `{items, total}` envelope. The endpoint `GET /v1/health/graphs/{name}` returns the object itself, with no envelope.

Read the rows from `.items[]`.

---

## List the accumulator health

```bash
curl -s http://localhost:8080/v1/health/accumulators \
  -H "Authorization: Bearer $API_KEY" | jq
```

Response (the example shows some of the fields of a row):

```json
{
  "items": [
    {
      "name": "orderbook",
      "reactor": "market_pipeline_reactor",
      "state": "live",
      "last_event_at": "2026-06-21T20:21:41.283+00:00",
      "events_total": 9861,
      "error": null,
      "status": "live"
    }
  ],
  "total": 1
}
```

`state` is the health label. `last_event_at` and `events_total` show the freshness of the source. To find a stalled source, watch the age of `last_event_at`. The web UI shows a source as degraded when it stops its events, also when its socket is open. `events_total` only increases; to get a rate, subtract the values of two polls.

For a batch or state accumulator, a row also has `buffer_depth` and `buffer_capacity`.

### Accumulator health states

| State | Meaning |
|-------|---------|
| `starting` | The runtime loads the checkpoint from the DAL. This is normal at startup |
| `connecting` | The checkpoint is loaded and the source task starts (stream accumulators) |
| `live` | The accumulator processes events |
| `disconnected` | The accumulator lost the broker connection and tries again. The data can be stale |
| `socket_only` | The accumulator has no source of its own (passthrough, state). This state is healthy |

A `disconnected` accumulator still accepts socket pushes, but it receives nothing from its broker topic. If its reactor is `live`, the reactor goes to `degraded`.

---

## List the reactor health

```bash
curl -s http://localhost:8080/v1/health/graphs \
  -H "Authorization: Bearer $API_KEY" | jq
```

Response (the example shows some of the fields of a row):

```json
{
  "items": [
    {
      "name": "market_pipeline",
      "health": {
        "state": "live"
      },
      "accumulators": ["orderbook", "pricing"],
      "paused": false
    },
    {
      "name": "rate_monitor",
      "health": {
        "state": "warming",
        "healthy": ["exchange_rate_poller"],
        "waiting": ["fx_stream"]
      },
      "accumulators": ["exchange_rate_poller", "fx_stream"],
      "paused": false
    }
  ],
  "total": 2
}
```

A row also has `reactor`, `reaction_mode`, `input_strategy`, `fires`, `last_fired_at` and `topology`.

### Reactor health states

| State | Meaning |
|-------|---------|
| `starting` | The reactor loads its cache from the DAL and starts its accumulators |
| `warming` | Some accumulators are healthy and the reactor waits for the others. The row has the lists `healthy` and `waiting` |
| `live` | All accumulators are healthy and the reactor evaluates its reaction criteria |
| `degraded` | The reactor was live and one or more accumulators disconnected. The row has the list `disconnected` |

If the server has no health channel for the reactor, `health` is `{"state": "running"}`, or `{"state": "stopped"}` when the reactor task has exited.

The `paused` field shows if the reactor is paused. A paused reactor accepts boundaries, but it does not start a traversal. Use a pause for a maintenance window.

### The synthetic source `persist`

A reactor can also go to `degraded` because of persistence failures, with no accumulator outage. The reactor writes its cache, its dirty flags and its sequence to the DAL. If these writes fail 5 times in sequence, the reactor goes to `degraded`:

```json
{
  "name": "market_pipeline",
  "health": {
    "state": "degraded",
    "disconnected": ["persist"]
  },
  "accumulators": ["orderbook", "pricing"],
  "paused": false
}
```

`persist` is a synthetic source name, not an accumulator. It tells you that the checkpoint writes of the reactor fail. All real accumulators can be `live`. The reactor is at risk because a crash recovery would lose recent boundary state.

When the next persist write succeeds, the reactor goes back to `live`.

To tell this state from a real accumulator disconnect, look for `persist` in the `disconnected` list. If it is there, read the counter `cloacina_reactor_persist_failures_total`. Its `kind` label names the branch that fails: `cache_serialize`, `dirty_serialize`, `seq_serialize` or `save`.

---

## Get the detail of one graph

```bash
curl -s http://localhost:8080/v1/health/graphs/market_pipeline \
  -H "Authorization: Bearer $API_KEY" | jq
```

Response when the graph is healthy:

```json
{
  "name": "market_pipeline",
  "health": {
    "state": "live"
  },
  "accumulators": ["orderbook", "pricing"],
  "paused": false
}
```

Response when the graph is degraded:

```json
{
  "name": "market_pipeline",
  "health": {
    "state": "degraded",
    "disconnected": ["orderbook"]
  },
  "accumulators": ["orderbook", "pricing"],
  "paused": false
}
```

The endpoint returns `404 Not Found` if no graph that the caller can see has this name. The detail also has `source_package`, the package that defines the graph.

---

## Inspect the reactor firings

The `fires` counter gives the total. Each reactor also keeps a log of recent firings and a count for each minute. These show what fired, not only how many.

Recent firings, newest first (`limit` has a default of 50 and a maximum of 200):

```bash
curl -s "http://localhost:8080/v1/health/reactors/market_pipeline_reactor/fires?limit=5" \
  -H "Authorization: Bearer $API_KEY" | jq
```

```json
{
  "items": [
    { "fired_at": "2026-06-21T20:21:51.300+00:00", "ok": true,  "error": null, "duration_ms": 1 },
    { "fired_at": "2026-06-21T20:21:49.297+00:00", "ok": false, "error": "node 'evaluate' failed: …", "duration_ms": 4 }
  ],
  "total": 2
}
```

Each entry has the result (`ok`), the failure detail (`error`) and the duration of the traversal (`duration_ms`). Entries also have `inputs`, `outputs` and `manual`. Use this log to find why the graph of a reactor fails.

The count of firings for each minute of the last 60 minutes, oldest first, with zero for a minute that has no firing:

```bash
curl -s "http://localhost:8080/v1/health/reactors/market_pipeline_reactor/fires/timeseries" \
  -H "Authorization: Bearer $API_KEY" | jq -c '.buckets'
# [0,0,0,2870,6906,26]
```

The web UI uses this data for the fire-activity heatmap of the graph view. For dashboards and alerts, use the counter `cloacina_reactor_fires_total` and the histogram `cloacina_reactor_fire_duration_seconds` (see the [metrics catalog](../../../reference/metrics-catalog/)). The firings log and the timeseries are for a quick look.

---

## CLI shortcut

The `cloacinactl graph` commands call the HTTP endpoints above. They print a table, or the raw envelope with `-o json`:

```sh
# List each loaded graph (calls /v1/health/graphs)
cloacinactl --profile prod graph list

# Show one graph (calls /v1/health/graphs/{name})
cloacinactl --profile prod graph status market_pipeline

# List accumulators (calls /v1/health/accumulators)
cloacinactl --profile prod graph accumulators
```

For a script, add `-o json` and read the envelope:

```sh
cloacinactl --profile prod graph list -o json | jq '.items[] | select(.health.state != "live")'
```

The CLI uses the same API key as a direct `curl`. See [Use CLI profiles](../../service/use-cli-profiles/) for the profile setup.

---

## Readiness integration

The `/ready` endpoint checks the platform of the server only: the database connection and the embedded Python runtime.

```bash
curl -s http://localhost:8080/ready | jq
```

Ready:

```json
{"status": "ready"}
```

Database unreachable (`503 Service Unavailable`):

```json
{
  "status": "not ready",
  "reason": "database unreachable"
}
```

Python runtime not usable (`503 Service Unavailable`). Only a restart of the process fixes this state. The server log names the package that caused it:

```json
{
  "status": "not ready",
  "reason": "python runtime unavailable; restart required"
}
```

Use `/ready` as your Kubernetes readiness probe:

```yaml
readinessProbe:
  httpGet:
    path: /ready
    port: 8080
  initialDelaySeconds: 5
  periodSeconds: 10
  failureThreshold: 3
```

A crashed graph or a `degraded` reactor does not change `/ready`. Thus one bad package cannot remove all server replicas from the load balancer. Monitor graph health with `/v1/health/graphs` and the metrics.

---

## Monitor with metrics

For long-term monitoring, scrape `/metrics`. Do not poll the health endpoints. These are the related counters and histograms (the full list is in the [Metrics Catalog](../../../reference/metrics-catalog/)):

| Metric | Type | Labels | Use |
|---|---|---|---|
| `cloacina_reactor_persist_failures_total` | counter | `graph`, `reactor`, `kind` | Causes the `persist` degraded state. Alert on a rate above zero |
| `cloacina_reactor_fire_duration_seconds` | histogram | `graph`, `reactor` | The latency of each firing |
| `cloacina_reactor_fires_total` | counter | `graph`, `reactor`, `strategy` | The firings of each reactor |
| `cloacina_accumulator_events_total` | counter | `graph`, `accumulator`, `kind` | The event throughput of each accumulator |

Set an alert for a persist failure rate above zero over a time window. The alert then occurs before the fifth failure in sequence moves the reactor to `degraded`.

---

## Monitoring script

This script polls all graphs and prints an alert for each graph that is not live:

```bash
#!/usr/bin/env bash
set -euo pipefail

BASE_URL="${CLOACINA_URL:-http://localhost:8080}"
API_KEY="${API_KEY:?API_KEY must be set}"

graphs=$(curl -sf "${BASE_URL}/v1/health/graphs" \
  -H "Authorization: Bearer ${API_KEY}")

echo "$graphs" | jq -r '.items[] | select(.health.state != "live") |
  "ALERT: reactor \(.name) is \(.health.state) — disconnected: \(.health.disconnected // "none")"'
```

Save the script as `check-graphs.sh` and make it executable. Run it from cron or from your monitoring system.

---

## What to do when a reactor is degraded

A `degraded` reactor still runs. The action depends on the names in the `disconnected` list.

**If the list contains an accumulator name:** the reactor continues to evaluate its criteria. It fires the graph with the last cached value of the disconnected accumulator.

1. Find the disconnected accumulator in the `disconnected` list of the reactor health.
2. Get the accumulator health with `GET /v1/health/accumulators`. Look for the state `disconnected`.
3. Make sure that the broker is reachable and that the topic exists.
4. Read the server logs for the reconnect attempts of the accumulator.

When the accumulator connects again and returns to `live`, the reactor recovers.

**If the list contains `"persist"`:** see [the synthetic source `persist`](#the-synthetic-source-persist) above. Read `cloacina_reactor_persist_failures_total{kind=...}` to find the DAL write that fails. Common causes are a full disk, no free database connections, or a short database outage. The reactor recovers on the next successful write.

## Related

- [Monitoring Executions](../../embed/monitoring-executions/)
- [Choosing and using accumulator types](../accumulator-types/)
- [Metrics Catalog](../../../reference/metrics-catalog/)
- [Observability](../../../explanation/service/observability/)
- [Deploying the API Server](../../service/deploying-the-api-server/)
