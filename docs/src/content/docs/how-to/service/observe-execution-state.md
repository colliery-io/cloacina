---
title: "How to Observe Execution State"
description: "Monitor running workflows: metrics, logs, request-id correlation, and OpenTelemetry tracing."
sidebar:
  order: 28
  label: "Observe Execution State"
---

This guide shows the four observability surfaces of `cloacina-server`: the `/metrics` endpoint, structured logs, the `x-request-id` header, and OpenTelemetry tracing.

`cloacinactl daemon` gives the structured logs and `cloacinactl daemon status` only (see the [CLI reference](../../../reference/cli/#daemon-status)). The embedded library has no `/metrics` endpoint and no request middleware. Use the runner API (see [Monitoring Executions](../../embed/monitoring-executions/)), and connect `cloacina::init_logging` or your own `tracing` subscriber to the log system of your service.

During an incident, use the surfaces together:

1. Find a metric with an unusual value.
2. Get the `x-request-id` of an affected request.
3. Search the logs for the request ID.
4. If you use OpenTelemetry, find the spans of the request.

## Prometheus metrics

`cloacina-server` gives Prometheus metrics at `GET /metrics`, with no authentication. By default, `/metrics` is on the main listener (`--bind`). If you set `--metrics-bind` (or `CLOACINA_METRICS_BIND`), the server gives `/metrics` only on that address, and the main listener returns 404 for it.

> **`/metrics` has no authentication.** To control access, put it behind a reverse proxy, or serve it on a private address with `--metrics-bind`. See [HTTP API Reference](../../../reference/http-api/#operational-caveats).

The server exports each duration as a Prometheus summary, with no `_bucket` series: read a quantile from the `quantile` label. The [Metrics Catalog](../../../reference/metrics-catalog/) gives each metric and its labels.

### Alert queries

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

## Structured logs

`cloacina-server` and `cloacinactl daemon` write logs to two places:

- **stderr**: lines for people, for `journalctl` or Docker logs. For `cloacina-server`, set `--log-format json` (or `CLOACINA_LOG_FORMAT=json`) to write JSON lines to stderr.
- **`<home>/logs/`** (default `~/.cloacina/logs/`): JSON files with daily rotation. The server writes `cloacina-server.YYYY-MM-DD.log`. The daemon writes `cloacina.YYYY-MM-DD.log`. `--log-retention-days` sets the number of files to keep (default 14; `0` keeps all files).

Each JSON line has these fields:

| Field | Always present | Description |
|---|---|---|
| `timestamp` | yes | RFC 3339 timestamp. |
| `level` | yes | `TRACE` / `DEBUG` / `INFO` / `WARN` / `ERROR`. |
| `target` | yes | Module path (for example, `cloacina_server::routes::workflows`). |
| `fields.message` | yes | The log message. Other fields of the event are also in `fields`. |
| `span` | in a span | The fields of the current span. |
| `spans` | in a span | The list of all open spans, outermost first, each with its fields. |

The server opens a `request` span for each HTTP request. Its fields are `request_id`, `method`, `path`, and (after authentication) `tenant_id`, `key_id` and `role`. `path` is the template of the route, for example `/v1/tenants/{tenant_id}/keys/{key_id}`, or `(no route)`. It does not hold the values of the caller. A line that the server writes while a task runs has the IDs of the task under `span`.

Set the level with `RUST_LOG`, for example `RUST_LOG=cloacina=debug,cloacina_server=debug,axum=info`. The global `--verbose` / `-v` flag sets the `debug` level.

## Request ID correlation

The server middleware gives each HTTP request a new UUID (universally unique identifier). The server returns it in the `x-request-id` header. Each log line that the server writes in that request has the same UUID as the `request_id` field of the `request` span. Log the header in your clients, so that the operations team can find the cause of a failed call.

To get all the log lines of one request, with its `WARN` and `ERROR` lines:

```bash
REQUEST_ID="3f6c3dde-8e22-4f4a-bd15-1bea4c2b4f59"
jq --arg rid "$REQUEST_ID" \
    'select(any(.spans[]?; .request_id == $rid))' \
    ~/.cloacina/logs/cloacina-server.$(date +%F).log
```

## OpenTelemetry tracing

OpenTelemetry tracing is in `cloacina-server` builds with the `telemetry` Cargo feature only. The `Dockerfile` of the repository does not enable this feature. With the feature, set `OTEL_EXPORTER_OTLP_ENDPOINT`. Then `cloacina-server` sends spans over gRPC to an OTLP (OpenTelemetry Protocol) collector, for example Jaeger, Tempo, Honeycomb or Datadog. Without the variable, the server sends no spans.

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT="http://otel-collector.internal:4317"
export OTEL_SERVICE_NAME="cloacina-prod"   # Default: "cloacina"
```

Each HTTP request has a span with the name `request`. Its attributes include `request_id`, `method` and `path`. Thus you can go from a log line to its trace, and back, with the request ID.
