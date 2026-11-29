---
title: "How to Observe Execution State"
description: "Monitor running workflows: metrics, logs, request-id correlation, and OpenTelemetry tracing."
sidebar:
  order: 28
  label: "Observe Execution State"
---

This guide shows the four observability surfaces of Cloacina: the
`/metrics` endpoint, structured logs, the `x-request-id` header, and
OpenTelemetry tracing. It also shows how to connect each one to your
operations tools.

> **When to use this guide:** to find the cause of a stuck workflow, to make
> dashboards, to find the log lines of a failed API request, or to send
> traces to your APM (application performance monitoring) tool.

> **Scope:** `cloacina-server` gives all four surfaces. `cloacinactl daemon`
> gives the structured logs and the `daemon status` command only. It has no
> HTTP API, thus it has no `/metrics` endpoint and no `x-request-id`. If you
> embed the library in your own process, there is no `/metrics` endpoint
> and no request middleware. Use the runner API to monitor executions (see
> [Monitoring Executions](../monitoring-executions/)). Connect
> `cloacina::init_logging` (or your own `tracing` subscriber) to the log
> system of your service.

## The four surfaces

| Surface | What it tells you | Notes |
|---|---|---|
| `/metrics` (Prometheus) | "How many workflows run? What is the p99 task duration?" | Counters, histograms and gauges. |
| Structured logs (stderr and a JSON file) | "What did the server do in the last hour?" | Daily rotation. One JSON object per line in the file. |
| `x-request-id` header | "Which log lines are for this failed API call?" | The server middleware sets it on each response. |
| OpenTelemetry tracing | "Where did this 5-second request use its time?" | Needs the `telemetry` build feature and `OTEL_EXPORTER_OTLP_ENDPOINT`. |

Use the surfaces together. For example, during an incident:

1. Find a metric with an unusual value.
2. Get the `x-request-id` of an affected request.
3. Search the logs for the request ID.
4. If you use OpenTelemetry, find the spans of the request.

## Surface 1: Prometheus metrics

`cloacina-server` gives Prometheus metrics at `GET /metrics`, with no
authentication. The content type is `text/plain; version=0.0.4`. Each
Prometheus-compatible scraper can read it. By default, `/metrics` is on the
main listener (`--bind`). If you set `--metrics-bind` (or
`CLOACINA_METRICS_BIND`), the server gives `/metrics` only on that address,
and the main listener returns 404 for it.

### Counters

```text
cloacina_workflows_total{status="completed",reason="ok",workflow,tenant}
cloacina_workflows_total{status="failed",reason="dependency_failed",workflow,tenant}
cloacina_tasks_total{status="completed",reason="ok",workflow,tenant}
cloacina_tasks_total{status="failed",reason="task_error",workflow,tenant}
cloacina_tasks_total{status="retried",reason="timeout",workflow,tenant}
cloacina_api_requests_total{method="POST",status="201"}
```

The failure `reason` labels of `cloacina_tasks_total` are: `task_error`,
`timeout`, `validation_failed`, `infrastructure`, `context_load_failed`,
`context_too_large`, `task_not_found`, `claim_lost` and `unknown`.
`status="retried"` is an attempt that failed and has a scheduled retry.

`workflow` is the workflow name. `tenant` is the tenant schema (`public` for
the default tenant). The server keeps at most 100 workflow names for each
tenant and uses `other` after that. See the
[Metrics Catalog](../../../reference/metrics-catalog/).

### Durations

The server exports each duration as a Prometheus summary. There is no
`_bucket` series. Read a quantile from the `quantile` label.

```text
cloacina_api_request_duration_seconds{method,status,quantile}
cloacina_workflow_duration_seconds{quantile}
cloacina_task_duration_seconds{quantile}
```

### Gauges

```text
cloacina_active_workflows{tenant}
cloacina_active_tasks{tenant}
cloacina_waiting_tasks{tenant, pool, priority}
cloacina_oldest_waiting_task_age_seconds{tenant, pool, priority}
cloacina_schedule_lag_seconds{tenant}
```

### Useful alert queries

```promql
# Task failure rate is high
sum(rate(cloacina_tasks_total{status="failed"}[5m]))
  / sum(rate(cloacina_tasks_total[5m])) > 0.05

# p99 task duration
cloacina_task_duration_seconds{quantile="0.99"}

# Failed executions, with the workflow and tenant to name in the alert
sum by (tenant, workflow) (
    increase(cloacina_workflows_total{status="failed"}[15m])) > 0

# Backlog: a task waited for capacity for more than 5 minutes
cloacina_oldest_waiting_task_age_seconds > 300

# A cron schedule is more than 2 minutes late
cloacina_schedule_lag_seconds > 120

# Stuck active workflows (no change for 30 minutes)
sum by (tenant) (cloacina_active_workflows) > 0
  unless sum by (tenant) (changes(cloacina_workflows_total[30m])) > 0
```

### Scrape configuration

Prometheus configuration:

```yaml
scrape_configs:
  - job_name: cloacina
    static_configs:
      - targets: ['cloacina.internal:8080']
    metrics_path: /metrics
```

> **`/metrics` has no authentication.** To control access, put it behind a
> reverse proxy, or serve it on a private address with `--metrics-bind`. See
> [HTTP API Reference](../../../reference/http-api/#operational-caveats).

## Surface 2: Structured logs

`cloacina-server` and `cloacinactl daemon` write logs to two places:

- **stderr**: human-readable lines, for `journalctl` or Docker logs. For
  `cloacina-server`, set `--log-format json` (or `CLOACINA_LOG_FORMAT=json`)
  to write JSON lines to stderr.
- **`<home>/logs/`** (default `~/.cloacina/logs/`): JSON files with daily
  rotation. The server writes `cloacina-server.YYYY-MM-DD.log`. The daemon
  writes `cloacina.YYYY-MM-DD.log`. `--log-retention-days` sets the number
  of files to keep (default 14; `0` keeps all files).

Each JSON line has these fields:

| Field | Always present | Description |
|---|---|---|
| `timestamp` | yes | RFC 3339 timestamp. |
| `level` | yes | `TRACE` / `DEBUG` / `INFO` / `WARN` / `ERROR`. |
| `target` | yes | Module path (for example, `cloacina_server::routes::workflows`). |
| `fields.message` | yes | The log message. Other fields of the event are also in `fields`. |
| `span` | in a span | The fields of the current span. |
| `spans` | in a span | The list of all open spans, outermost first, each with its fields. |

The server opens a `request` span for each HTTP request. Its fields are
`request_id`, `method`, `path`, and (after authentication) `tenant_id`,
`key_id` and `role`. A line that the server writes while a task runs has the
IDs of the task under `span`.

### Filter

Set the level with `RUST_LOG`:

```bash
RUST_LOG=info cloacinactl server start ...
RUST_LOG=cloacina=debug,cloacina_server=debug,axum=info \
    cloacinactl server start ...
```

Or use the global `--verbose` / `-v` flag. It sets the `debug` level.

### Search

The JSON log has one object on each line. Use standard tools:

```bash
# All errors in the log of today
jq 'select(.level == "ERROR")' ~/.cloacina/logs/cloacina-server.$(date +%F).log

# All lines of one request
jq --arg rid "$REQUEST_ID" \
    'select(any(.spans[]?; .request_id == $rid))' \
    ~/.cloacina/logs/cloacina-server.$(date +%F).log
```

## Surface 3: Request ID correlation

The server middleware gives each HTTP request a new UUID (universally
unique identifier). The server returns it in the `x-request-id` header:

```
> POST /v1/tenants/acme/workflows/etl/execute
< HTTP/1.1 202 Accepted
< x-request-id: 3f6c3dde-8e22-4f4a-bd15-1bea4c2b4f59
```

Each log line that the server writes in that request has the same UUID as
the `request_id` field of the `request` span.

### Find the log lines of a 500 error

1. Get the `request_id` from the response. Or configure your client to log
   it.
2. Get all the log lines of that request:

```bash
REQUEST_ID="3f6c3dde-8e22-4f4a-bd15-1bea4c2b4f59"
jq --arg rid "$REQUEST_ID" \
    'select(any(.spans[]?; .request_id == $rid))' \
    ~/.cloacina/logs/cloacina-server.$(date +%F).log
```

The result includes the `WARN` and `ERROR` lines that the server wrote for
the request. These lines include the cause of the error.

### Show the request ID in client tools

When your client calls the server, log the `x-request-id` response header
with the result. If the request fails, the operations team can use that ID
to find the cause on the server. They do not need to compare timestamps.

## Surface 4: OpenTelemetry tracing

OpenTelemetry tracing is in `cloacina-server` builds with the `telemetry`
Cargo feature only. The `Dockerfile` of the repository does not enable this
feature. If the feature is enabled and you set `OTEL_EXPORTER_OTLP_ENDPOINT`,
`cloacina-server` sends spans to an OTLP (OpenTelemetry Protocol) collector
over gRPC. Examples are Jaeger, Tempo, Honeycomb and Datadog.

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT="http://otel-collector.internal:4317"
export OTEL_SERVICE_NAME="cloacina-prod"   # Default: "cloacina"

cloacinactl server start ...
```

The server sends each `tracing` span as an OpenTelemetry span. Each HTTP
request has a span with the name `request`. Its attributes include
`request_id`, `method` and `path`. Thus you can go from a log line to its
trace, and back, with the request ID.

### Without an exporter

If `OTEL_EXPORTER_OTLP_ENDPOINT` is not set, the server does not start the
OpenTelemetry layer and sends no spans.

## The `daemon status` command

For a local daemon, `cloacinactl daemon status` shows the current state:

```text
$ cloacinactl daemon status
Status:       OK
PID:          41872
Uptime:       2d 14h 32m
Database:     sqlite (connected)
Workflows:    2 active
Packages:     7 loaded
Last reconcile: 2026-04-02T14:31:18+00:00
```

The command reads the values from the Unix socket `daemon.sock` in the
daemon home. Thus it is a local probe, with no HTTP and no authentication.
`Status` is `OK`, `DEGRADED` or `UNHEALTHY`.

## Verification checklist

After you connect the surfaces, make sure that:

- [ ] `curl http://localhost:8080/metrics | grep cloacina_` returns
  metrics. If you set `--metrics-bind`, use that address.
- [ ] The log lines of request handlers have a `request` span with a
  `request_id`.
- [ ] An HTTP response has the `x-request-id` header.
- [ ] If you use OpenTelemetry, a request to `/health` makes a span in the
  UI of your tracing tool.
- [ ] Prometheus scrapes `cloacina-server` with no errors.

## Related

- [HTTP API Reference](../../../reference/http-api/) — all the endpoints, the `/metrics` behaviour and the operational caveats.
- [Production Deployment](../../service/production-deployment/) — TLS termination and the reverse proxy; how to control access to `/metrics`.
- [Daemon Status & Health](../../../reference/cli/#daemon-status) — the full `daemon status` output reference.
- [Metrics Catalog](../../../reference/metrics-catalog/) — each `cloacina_*` metric with its labels, a description and PromQL examples.
