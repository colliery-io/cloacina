---
title: "Monitoring Computation Graph Health"
description: "How to inspect accumulator and reactor health via the Cloacina API and the cloacinactl graph commands."
sidebar:
  order: 20
---

This guide shows how to monitor the health of computation graphs, accumulators and reactors on a server. You use the HTTP API of the server. The `cloacinactl graph` commands (`list`, `status`, `accumulators`) call the same endpoints (see the [CLI reference](../../../reference/cli/)).

## Prerequisites

- A server that runs (see [Deploying the API Server](../../service/deploying-the-api-server/)).
- A valid API key in `API_KEY`.
- At least one computation graph that the server has loaded.

## Health endpoints

| Endpoint | Purpose |
|----------|---------|
| `GET /v1/health/accumulators` | Status of each accumulator |
| `GET /v1/health/reactors` | Status of each loaded reactor, also a reactor with no graph |
| `GET /v1/health/graphs` | Status of each loaded graph and its reactor |
| `GET /v1/health/graphs/{name}` | Status of one graph |

These endpoints need an API key. Each list endpoint returns the `{items, total}` envelope: read the rows from `.items[]`. `GET /v1/health/graphs/{name}` returns the object itself, with no envelope. It returns `404 Not Found` if no graph that the caller can see has this name.

The health of a tenant workload does not change `/ready`. A crashed graph or a `degraded` reactor does not make `/ready` fail, so one bad package cannot remove all server replicas from the load balancer. To find a crashed graph, use `GET /v1/health/graphs`. The `/ready` responses are in the [HTTP API reference](../../../reference/http-api/).

## List the accumulator health

```bash
curl -s http://localhost:8080/v1/health/accumulators \
  -H "Authorization: Bearer $API_KEY" | jq '.items'
```

A row has `name`, `reactor`, `state`, `last_event_at`, `events_total`, `error` and `status`. For a batch or state accumulator, a row also has `buffer_depth` and `buffer_capacity`.

To find a stalled source, watch the age of `last_event_at`. The web UI shows a source as degraded when it stops its events, also when its socket is open. `events_total` only increases; to get a rate, subtract the values of two polls.

### Accumulator health states

| State | Meaning |
|-------|---------|
| `starting` | The runtime loads the checkpoint from the DAL. This is normal at startup |
| `connecting` | The checkpoint is loaded and the source task starts (stream accumulators) |
| `live` | The accumulator processes events |
| `disconnected` | The accumulator lost the broker connection and tries again. The data can be stale |
| `socket_only` | The accumulator has no source of its own (passthrough, state). This state is healthy |

A `disconnected` accumulator still accepts socket pushes, but it receives nothing from its broker topic. If its reactor is `live`, the reactor goes to `degraded`.

## List the reactor health

```bash
curl -s http://localhost:8080/v1/health/graphs \
  -H "Authorization: Bearer $API_KEY" | jq
```

A row in a warming state:

```json
{
  "name": "rate_monitor",
  "health": { "state": "warming", "healthy": ["exchange_rate_poller"], "waiting": ["fx_stream"] },
  "accumulators": ["exchange_rate_poller", "fx_stream"],
  "paused": false
}
```

A row also has `reactor`, `reaction_mode`, `input_strategy`, `fires`, `last_fired_at` and `topology`. The detail of one graph also has `source_package`, the package that defines the graph.

### Reactor health states

| State | Meaning |
|-------|---------|
| `starting` | The reactor loads its cache from the DAL and starts its accumulators |
| `warming` | Some accumulators are healthy and the reactor waits for the others. The row has the lists `healthy` and `waiting` |
| `live` | All accumulators are healthy and the reactor evaluates its reaction criteria |
| `degraded` | The reactor was live and one or more accumulators disconnected. The row has the list `disconnected` |

If the server has no health channel for the reactor, `health` is `{"state": "running"}`, or `{"state": "stopped"}` when the reactor task has exited.

On a server without single trust, a reactor runs on an agent of its tenant. The server answers these endpoints from what the owner agent reports ([Reactors on agents](../../../explanation/service/execution-agent-fleet/#reactors-on-agents)). Four more states come from the server:

| State | Meaning |
|-------|---------|
| `unassigned` | The reactor has no owner agent. Its injected events and manual fires wait until an agent of the tenant takes it. `wait_reason` has the `code` and the `message` that say why ([A reactor is unassigned](../../../reference/troubleshooting/#a-reactor-is-unassigned)) |
| `starting` | The reactor has an owner agent that has sent no report yet |
| `failed` | The owner agent cannot run the reactor: its worker did not load the package, or it ended. `error` has the reason, `failures` the number of failures in a row, and `next_try_at` the time of the next try. The graphs and the accumulators of the reactor show the same health |
| `stale` | The last report of the owner agent is older than 90 seconds. The health is `{"state": "stale", "reported_at": "<time>", "last": <the health of that report>}`. The counters and the fires are those of that report |

A row of `GET /v1/health/reactors` for such a reactor also has these fields. They are `null` for a reactor that runs in the server process.

| Field | Meaning |
|-------|---------|
| `owner_agent_id` | The agent that runs the reactor now. `null` while the reactor is `unassigned` |
| `epoch` | The epoch of the reactor. It rises by one each time the server gives the reactor to an agent |
| `reported_at` | The time at which the server stored the last report of the owner. `null` until the owner has sent one |

```json
{
  "name": "rate_monitor",
  "health": { "state": "live" },
  "accumulators": ["exchange_rate_poller", "fx_stream"],
  "paused": false,
  "fires": 42,
  "owner_agent_id": "agent-7f3a",
  "epoch": 2,
  "reported_at": "2026-12-05T10:15:30+00:00"
}
```

`cloacinactl reactor list` shows the reactors with their health, their owner agent, their epoch and the time of the last report. The last known health of a stale reactor and the reason of a failure are under the row:

```text
NAME          HEALTH  FIRES  OWNER       EPOCH  REPORTED
order_totals  stale   41     agent-7f3a  2      2026-12-05T10:12:02+00:00
  last known health: live
rate_monitor  failed  0      agent-7f3a  5      2026-12-05T10:15:30+00:00
  reason: reactor 'rate_monitor': package 'rates': Python workflow import failed: No module named 'numpy'
  next try: 2026-12-05T10:15:38+00:00
```

The graphs and the accumulators of a reactor with a stale report show `stale` too.

When `paused` is `true`, the reactor accepts boundaries but starts no traversal.

### The synthetic source `persist`

A reactor can also go to `degraded` because of persistence failures, with no accumulator outage. The reactor writes its cache, its dirty flags and its sequence to the DAL. If these writes fail 5 times in sequence, the reactor goes to `degraded`, and its `disconnected` list holds `"persist"`.

`persist` is a synthetic source name, not an accumulator. It tells you that the checkpoint writes of the reactor fail. All real accumulators can be `live`. The reactor is at risk because a crash recovery would lose recent boundary state. When the next persist write succeeds, the reactor goes back to `live`.

The counter `cloacina_reactor_persist_failures_total` counts these failures. Its `kind` label names the branch that fails: `cache_serialize`, `dirty_serialize`, `seq_serialize` or `save`. Set an alert for a rate above zero over a time window. The alert then occurs before the fifth failure in sequence moves the reactor to `degraded`.

### A checkpoint over the maximum

A reactor also shows `degraded` while its checkpoint is over `--reactor-checkpoint-max-bytes` (256 KiB by default). The health then has `checkpoint_over_max`:

```json
{
  "state": "degraded",
  "disconnected": [],
  "checkpoint_over_max": {
    "bytes": 301224,
    "max_bytes": 262144,
    "largest_accumulators": [{ "name": "history", "bytes": 288410 }]
  }
}
```

For a reactor on an agent, the agent does not send such a checkpoint. The reactor keeps running, nothing after its last stored checkpoint is durable, and the agent does not ack its injected events until a checkpoint fits.

For a reactor in the server process (`--single-trust`), the checkpoint is the rows of the reactor in the database. `bytes` is the size of those rows. The server does not write them until the state fits again.

`bytes` does not count the queue of a `sequential` reactor. `largest_accumulators` names at most 3 accumulators, the largest first. The counter is `cloacina_reactor_checkpoints_over_max_total`.

## Inspect the reactor firings

Each reactor keeps a log of recent firings and a count for each minute. Recent firings, newest first (`limit` has a default of 50 and a maximum of 200):

```bash
curl -s "http://localhost:8080/v1/health/reactors/market_pipeline_reactor/fires?limit=5" \
  -H "Authorization: Bearer $API_KEY" | jq
```

Each entry has the result (`ok`), the failure detail (`error`) and the duration of the traversal (`duration_ms`). Entries also have `fired_at`, `inputs`, `outputs` and `manual`. Use this log to find why the graph of a reactor fails.

`GET /v1/health/reactors/{name}/fires/timeseries` gives the count of firings for each minute of the last 60 minutes, oldest first, in `buckets`. A minute with no firing has zero.

The firings log and the timeseries are for a quick look. For dashboards and alerts, scrape `/metrics` and use `cloacina_reactor_fires_total` and `cloacina_reactor_fire_duration_seconds` (see the [metrics catalog](../../../reference/metrics-catalog/)).

## What to do when a reactor is degraded

A `degraded` reactor still runs. The action depends on the names in the `disconnected` list.

**If the list contains an accumulator name:** the reactor continues to evaluate its criteria. It fires the graph with the last cached value of the disconnected accumulator.

1. Find the disconnected accumulator in the `disconnected` list of the reactor health.
2. Get the accumulator health with `GET /v1/health/accumulators`. Look for the state `disconnected`.
3. Make sure that the broker is reachable and that the topic exists.
4. Read the server logs for the reconnect attempts of the accumulator.

When the accumulator connects again and returns to `live`, the reactor recovers.

**If the health has `checkpoint_over_max`:** make the state of the accumulators in `largest_accumulators` smaller. Use a lower `capacity` or `max_buffer_size`, or a pointer in place of the data. Or raise `--reactor-checkpoint-max-bytes`. See [Troubleshooting](../../../reference/troubleshooting/#a-reactor-is-degraded-checkpoint_over_max).

**If the list contains `"persist"`:** see [the synthetic source `persist`](#the-synthetic-source-persist) above. Read `cloacina_reactor_persist_failures_total{kind=...}` to find the DAL write that fails. Common causes are a full disk, no free database connections, or a short database outage. The reactor recovers on the next successful write.
