---
title: "Alert on a Failed Execution"
description: "Send a signed webhook when an execution fails, with no code in the workflow, and route it to Slack, PagerDuty or Alertmanager."
sidebar:
  order: 83
---

`cloacina-server` can send a JSON `POST` to one URL when an execution ends.
The workflow needs no code for this. The webhook is off until you set the URL.

You can get an alert in two ways:

- **The webhook** (this page): one request for each execution. It gives the
  workflow, the tenant, the failed tasks and their last error.
- **A Prometheus rule** on `cloacina_workflows_total`: it needs no server
  setting, but it gives counts only and no error text. See
  [Alertmanager](#alertmanager-no-webhook-needed).

## Turn it on

```bash
export CLOACINA_ALERT_WEBHOOK_SECRET='<a long random string>'
cloacina-server \
  --alert-webhook-url https://alerts.example.com/hook \
  --public-base-url https://cloacina.example.com
```

| Flag | Env var | Default | Purpose |
|------|---------|---------|---------|
| `--alert-webhook-url` | `CLOACINA_ALERT_WEBHOOK_URL` | — | The URL that gets the `POST`. It must be an `http` or `https` URL. Not set, or empty: the webhook is off. |
| `--alert-webhook-events` | `CLOACINA_ALERT_WEBHOOK_EVENTS` | `failed` | The outcomes that send an alert, comma-separated: `failed`, `completed`, `cancelled`, or `all`. |
| — | `CLOACINA_ALERT_WEBHOOK_SECRET` | — | The shared secret that signs each request. It is an environment variable only, so it is not in the process arguments. Not set: the server does not sign the requests. |
| `--alert-webhook-timeout-s` | `CLOACINA_ALERT_WEBHOOK_TIMEOUT_S` | `10` | The time in seconds for one request. The minimum is 1. |
| `--alert-webhook-max-attempts` | `CLOACINA_ALERT_WEBHOOK_MAX_ATTEMPTS` | `8` | The maximum number of sends of one alert. The minimum is 1. |
| `--public-base-url` | `CLOACINA_PUBLIC_BASE_URL` | — | The public URL of the server. When you set it, the alert contains absolute links. When you do not set it, the alert contains paths only. |

The server never writes the URL or the secret to the log. Log lines show only
the host of the URL, because a webhook URL often contains a token.

The server has one webhook for all tenants. The executions of all tenants go to
the same URL, and the payload gives the tenant. You cannot set a URL for each
tenant.

`cloacinactl server start` accepts the same flags and environment variables.
It also reads these keys of `[server]` in `config.toml`:

```toml
[server]
alert_webhook_url = "https://alerts.example.com/hook"
alert_webhook_events = ["failed"]
alert_webhook_timeout_s = 10
alert_webhook_max_attempts = 8
public_base_url = "https://cloacina.example.com"
```

The secret has no key in `config.toml`. Set `CLOACINA_ALERT_WEBHOOK_SECRET` in
the environment of `cloacinactl server start`. The server process gets it from
that environment.

### With the Helm chart

The `cloacina-server` chart has the values `alertWebhook.*`. The signing secret
comes from a Kubernetes Secret that you create. The chart does not accept the
secret as a plain value.

```sh
kubectl create secret generic cloacina-alerts \
  --from-literal=secret="$(openssl rand -hex 32)"
```

```yaml
alertWebhook:
  url: https://alerts.example.com/hook
  events: [failed]                 # failed, completed, cancelled, or all
  timeoutSeconds: 10
  maxAttempts: 8
  publicBaseUrl: https://cloacina.example.com
  secretRef:
    name: cloacina-alerts
    key: secret
```

If the URL contains a token, keep the URL in a Secret too. Put the URL under a
key of a Secret. Then set `alertWebhook.urlSecretRef.name` and `.key`, and do
not set `alertWebhook.url`. The chart renders the alert settings only when you
set a URL.

## What the server sends

The server sends a `POST` with `Content-Type: application/json` and these
headers:

| Header | Value |
|--------|-------|
| `X-Cloacina-Event` | `workflow_execution.failed`, `workflow_execution.completed` or `workflow_execution.cancelled` |
| `X-Cloacina-Delivery` | The execution ID. It is the same for each retry of one alert. |
| `X-Cloacina-Signature` | `t=<unix seconds>,v1=<hex HMAC-SHA256>`. The server sends it only when the secret is set. |

Example body:

```json
{
  "schema_version": 1,
  "event": "workflow_execution.failed",
  "tenant": "acme",
  "workflow": "nightly_etl",
  "workflow_version": "3",
  "package": "etl_pkg",
  "package_version": "1.4.2",
  "execution_id": "7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11",
  "status": "Failed",
  "trigger_origin": "schedule",
  "scheduled_time": "2026-11-25T02:00:00+00:00",
  "started_at": "2026-11-25T02:00:01.204+00:00",
  "finished_at": "2026-11-25T02:01:36.910+00:00",
  "error": "1 task(s) failed, 1 completed, 1 skipped",
  "failed_task_count": 1,
  "failed_tasks": [
    {
      "name": "load",
      "attempt": 3,
      "max_attempts": 3,
      "error": "connection refused"
    }
  ],
  "links": {
    "api_path": "/v1/tenants/acme/executions/7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11",
    "ui_path": "/executions/7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11",
    "api_url": "https://cloacina.example.com/v1/tenants/acme/executions/7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11",
    "ui_url": "https://cloacina.example.com/executions/7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11"
  }
}
```

| Field | Meaning |
|-------|---------|
| `schema_version` | `1`. It changes only when a field goes away or gets a new meaning. New fields can come without a change, so ignore the fields that you do not know. |
| `event` | `workflow_execution.failed`, `.completed` or `.cancelled`. |
| `tenant` | The tenant (schema) of the execution. `public` for the default tenant. |
| `workflow`, `workflow_version` | The name and the version that the execution records. |
| `package` | The package of the workflow. The server reads it from the task names. `null` for a workflow that is compiled into the binary, or for an execution with no task. |
| `package_version` | The package version that the execution is pinned to. `null` when the execution has no pin: no package, or the server dispatched no task of the execution. |
| `execution_id` | The ID of the execution. Use it to find a repeated alert. |
| `status` | The status of the execution in the database when the server made the alert: `Failed`, `Completed` or `Cancelled`. |
| `trigger_origin` | `schedule` (cron), `trigger`, `manual` (started through the API or the UI), or `null` when the server does not know. |
| `scheduled_time` | The time that the cron schedule asked for. `null` for other executions. |
| `started_at`, `finished_at` | RFC 3339, UTC. |
| `error` | The reason that the execution records, cut to 500 characters. |
| `failed_task_count`, `failed_tasks` | The tasks with the status `Failed`: name, attempt, max attempts and the last error text (cut to 500 characters). The list has 20 tasks at most. The count is the full number. |
| `links` | The execution in the API and in the web UI. The `*_url` fields are `null` when `--public-base-url` is not set. The UI link works when the server serves the [embedded UI](../deploy-the-web-ui/). |

The payload contains no context data and no secret. The error text of a task
is the text that the task returned. Do not put credentials in error messages.

## Verify the signature

The signature is the HMAC-SHA256 of the timestamp, a dot, and the raw request
body. The key is the shared secret. The result is in lower-case hex. Verify it
on the raw bytes, before you parse the JSON.

```python
import hashlib
import hmac
import time


def verify(secret: str, header: str, raw_body: bytes, tolerance_s: int = 300) -> bool:
    """`header` is the value of X-Cloacina-Signature."""
    parts = dict(item.split("=", 1) for item in header.split(","))
    timestamp = parts["t"]
    if abs(time.time() - int(timestamp)) > tolerance_s:
        return False  # too old: a replayed request
    expected = hmac.new(
        secret.encode(), timestamp.encode() + b"." + raw_body, hashlib.sha256
    ).hexdigest()
    return hmac.compare_digest(expected, parts["v1"])
```

The server signs each retry again with a new timestamp.

## Delivery

- The receiver must answer with a `2xx` status in the timeout. All other
  answers, a timeout and a connection error count as failed sends. The server does
  not follow redirects.
- After a failed send, the server waits and sends again. The waits are 30
  seconds, then 1, 2, 4 and 8 minutes, then 15 minutes for each subsequent
  send. A wait is never less than two times the timeout.
- With the default of 8 sends, the server stops the sends about 45 minutes after the
  execution ends. Then it logs `alert webhook: alert dropped` and increments
  `cloacina_alert_webhook_dropped_total`.
- The server drops an alert that it did not send in 24 hours after the
  execution ended.
- The engine stores the alert in the database in the same transaction that
  ends the execution. Thus a server restart does not lose the alert. With
  many server replicas, one replica sends each alert.
- Delivery is **at least once**. The receiver can get the same alert two times
  if the answer of the receiver does not arrive. This also occurs if a server stops
  between the send and the record of the send. Use `execution_id` and `event`
  to find a repeated alert.
- A slow or stopped receiver does not slow the scheduler. The server looks
  for alerts to send every 5 seconds. Thus an alert goes out some seconds
  after the execution ends.

An execution that ended while the webhook was off sends no alert when you turn
the webhook on.

## Metrics

| Metric | Labels | Meaning |
|--------|--------|---------|
| `cloacina_alert_webhook_sent_total` | `event` | Requests that the receiver answered with `2xx`. |
| `cloacina_alert_webhook_failed_total` | `reason` | Failed sends that the server tries again: `timeout`, `status`, `transport`, `load`. |
| `cloacina_alert_webhook_dropped_total` | `reason` | Alerts that the server stopped: `attempts`, `expired`, `invalid`. |

Alert on the webhook itself:

```promql
increase(cloacina_alert_webhook_dropped_total[1h]) > 0
```

## Slack

A Slack incoming webhook accepts only the Slack JSON shape (`{"text": …}` or
blocks).

:::caution
Do not set `--alert-webhook-url` to a Slack webhook URL. Slack rejects the
Cloacina payload.
:::

Put a service between the server and Slack that changes the body:

- **Slack Workflow Builder**:
  1. Make a Slack workflow that starts "from a webhook".
  2. Declare the variables that you want. They must be top-level text fields:
     `workflow`, `tenant`, `execution_id` and `error` work. The nested fields
     `failed_tasks` and `links` do not work.
  3. Add a "send a message" step.
  4. Set `--alert-webhook-url` to the URL of the Slack workflow.

  Slack does not verify the Cloacina signature.
- **A small relay**: for example, a serverless function or an automation tool
  such as n8n. The relay verifies the signature. Then it posts to the Slack
  incoming webhook:

  ```json
  {
    "text": ":red_circle: *nightly_etl* failed for tenant *acme*\n1 task(s) failed, 1 completed, 1 skipped\n`load` (attempt 3 of 3): connection refused\n<https://cloacina.example.com/executions/7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11|Open the run>"
  }
  ```

## PagerDuty

The PagerDuty Events API v2 (`https://events.pagerduty.com/v2/enqueue`) also
needs its own JSON shape, with the routing key in the body. You cannot post the
Cloacina payload to it directly. Two methods need no code in Cloacina:

- **A relay**, as for Slack, that sends this body:

  ```json
  {
    "routing_key": "<the integration key of the PagerDuty service>",
    "event_action": "trigger",
    "dedup_key": "cloacina:acme:7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11",
    "payload": {
      "summary": "nightly_etl failed for tenant acme: 1 task(s) failed, 1 completed, 1 skipped",
      "source": "cloacina.example.com",
      "severity": "error",
      "component": "nightly_etl",
      "group": "acme",
      "custom_details": { "failed_tasks": [{ "name": "load", "error": "connection refused" }] }
    },
    "links": [{ "href": "https://cloacina.example.com/executions/7f1c4a52-0d3e-4a52-9b7e-2f6d1c0a9e11", "text": "Open the run" }]
  }
  ```

  Make `dedup_key` from `tenant` and `execution_id`. Then a repeated alert
  does not open a second incident.
- **Alertmanager**, which has a PagerDuty receiver: see the next section.

## Alertmanager (no webhook needed)

Each execution that completes or fails increments `cloacina_workflows_total`.
The labels are `status` (`completed` or `failed`), `reason`, `workflow` and
`tenant`. A Prometheus rule on this counter needs no server setting:

```yaml
groups:
  - name: cloacina
    rules:
      - alert: CloacinaRunFailed
        expr: |
          sum by (tenant, workflow) (
            increase(cloacina_workflows_total{status="failed"}[10m])
          ) > 0
        labels:
          severity: page
        annotations:
          summary: "{{ $labels.workflow }} failed for tenant {{ $labels.tenant }}"
```

Route the alert in Alertmanager:

```yaml
route:
  receiver: default
  routes:
    - matchers: ['alertname="CloacinaRunFailed"']
      group_by: [tenant, workflow]
      receiver: oncall

receivers:
  - name: default
  - name: oncall
    pagerduty_configs:
      - routing_key_file: /etc/alertmanager/pagerduty-key
    slack_configs:
      - api_url_file: /etc/alertmanager/slack-webhook-url
        channel: "#data-alerts"
```

This route does not give the execution ID, the failed tasks or the error text.
The `workflow` label has 100 names for each tenant at most, then `other`. See
the [Metrics Catalog](../../../reference/metrics-catalog/). The counter starts to
exist with the first failure. Thus `increase()` can miss one failure that
occurs between two scrapes just after a server start.

## Related

- [Metrics Catalog](../../../reference/metrics-catalog/)
- [Environment Variables](../../../reference/environment-variables/)
- [Configuration](../../../reference/configuration/)
