---
title: "HTTP Providers"
description: "The members, config, params and environment variables of the first-party HTTP providers"
sidebar:
  order: 9
---

This page describes the first-party HTTP providers. Each one is a **WASM**
provider, built for `wasm32-wasip3`. The host applies its grants. A member
can reach only the hosts of its `http` grant, the variables of its `env`
grant and the directories of its `fs` grant. To use a member, see [Consume a Constructor
Provider](../../how-to/constructors/consume-a-provider/).

## `cloacina-provider-http`

Use it for HTTP APIs and for generic webhooks.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `request` | task | `connection`, `method`, `url`, `headers`, `body`, `accepted_statuses`, `timeout_ms`, `output_dir`, `retry_on_429` | `request_body`, `request_path` | `status`, `headers`, `body_len`, `body` or `body_path`, `json` |
| `url_matches` | trigger | `connection`, `method`, `url`, `headers`, `body`, `timeout_ms`, `status`, `json_pointer`, `json_value`, `once` | none | `status`, `body`, `value` |

Give each config field but `retry_on_429`, which defaults to `false`. Give an
empty string for a text field that you do not use, and `0` for a number that
you do not use.

### A 429 answer and `retry_on_429`

Each member that sends a request as a task (`request`, `post_message`,
`trigger_incident`, `resolve_incident`) has the config field
`retry_on_429`. It defaults to `false`: leave it out, or set it to `true`.

| `retry_on_429` | A 429 answer |
|---|---|
| `false` | The task fails, and the engine does not retry it, whatever the retry policy of the task says. The error has the status and the `Retry-After` value. Use `false` when you do not know. This is the default. |
| `true` | The task fails, and the engine retries it by the retry policy of the task. The retry waits the `Retry-After` time when it is longer than the delay of the policy. A `Retry-After` date counts from the time of the answer. With no `Retry-After` header, the retry waits the delay of the policy. |

The member sends one request for each attempt. Another error status keeps
the retry policy of the task, with either value. The `url_matches` trigger
has no `retry_on_429`: the engine does not retry a failed poll, and the
trigger polls again at its next interval.

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `connection` | string | The name of the connection. It selects the credential variables. Letters, digits, `_`, `-` and `.`. Empty is permitted when no `${KEY}` is used. |
| `method` | string | `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, `OPTIONS` or another method. |
| `url` | string | `http://` or `https://`, with the host, the path and the query. A `${KEY}` is replaced by a credential. |
| `headers` | string | One header on each line: `Name: value`. A `${KEY}` in a value is replaced by a credential. Empty: no headers. |
| `body` | string | The request body. Empty: no body. |
| `accepted_statuses` | string | `request`: the statuses from 400 to 599 that do not fail the task, with commas between them, for example `404, 409`. |
| `timeout_ms` | integer | The time limit in milliseconds for the connection, the first byte and each wait between bytes. `0`: the default of the host. |
| `output_dir` | string | `request`: the directory for a body over 1 MiB. Empty: a body over 1 MiB fails the task. |
| `retry_on_429` | boolean | `request`: `true` retries the task after a 429, `false` (the default) does not. See [A 429 answer](#a-429-answer-and-retry_on_429). |
| `status` | integer | `url_matches`: the status to match. `0`: the status is not checked. |
| `json_pointer` | string | `url_matches`: a JSON Pointer (RFC 6901) into the response body, for example `/job/state`. Empty: the body is not checked. |
| `json_value` | string | `url_matches`: the value to match at `json_pointer`, as JSON text (`true`, `3`, `"done"`). Text that is not JSON is a string: `done` is the same as `"done"`. |
| `once` | boolean | `url_matches`: `true` fires once when the response starts to match. See below. |
| `request_body` | string or JSON, optional | `request`: the body for one run, in place of `body`. A string is sent as it is. Another JSON value is sent as JSON. |
| `request_path` | string, optional | `request`: the path and the query for one run, in place of those of `url`. It starts with `/`. |

The members do not add a `Content-Type` header. Put it in `headers`.

The params come from the context. When two `request` nodes in one workflow
need different values, set `request_body` or `request_path` in a task before
each one.

### What `request` puts in the context

| Key | When | Value |
|---|---|---|
| `status` | always | The status code. |
| `headers` | always | An object of the response headers, with lower-case names. |
| `body_len` | always | The size of the body in bytes. |
| `body` | a body of 1 MiB or less | The body as text. |
| `json` | the body is JSON | The body as a JSON value. |
| `body_path` | a body over 1 MiB | The path of the file in `output_dir`. |

A status from 400 to 599 fails the task, unless `accepted_statuses` has it.
The message has the status and the first 256 bytes of the body. A 429 fails
with the wait of its `Retry-After` header, and `retry_on_429` decides the
retry. For another status, the member does not retry: the retry policy of
the task decides. The member does not follow a redirect (3xx): it is a
response.

A body over 1 MiB goes to the file `<output_dir>/http-<16 hex digits>.body`.
The member needs a read-write grant on the directory: `fs = ["rw:<dir>"]`.
Nothing deletes the file. A later task reads it, and the workflow cleans the
directory.

### When `url_matches` fires

Each poll sends the request and reads the response:

1. With `status` set, a different status skips the poll. Any status can
   match, for example `404` for a resource that a user deleted.
2. With `status` set to `0`, a status from 400 to 599 fails the poll. The
   engine writes the error to the log and polls again at the next interval.
3. With `json_pointer` set, the poll matches when the body is JSON and the
   value at the pointer is equal to `json_value`. A body that is not JSON
   skips the poll.

Set `status`, `json_pointer`, or both. When you set both, both must match.
A poll with neither fails.

The fire context has `status`, `body` (the body as text, up to 1 MiB) and
`value` (the value at `json_pointer`).

### `once` and the cursor

- `once = false`: the trigger fires on each poll that matches. A URL that
  matches for one hour fires the workflow at each poll of that hour.
- `once = true`: the trigger fires when the response starts to match. It
  keeps `{"matched": <true or false>}` in its cursor. A poll that does not
  match sets `false`, so the next match fires again. The engine stores the
  cursor, so a restart does not cause a second fire for the same match.

A failed poll keeps the cursor.

### Environment variables

A `${KEY}` in `url` or in a header value is the value of the variable
`HTTP_<CONNECTION>_<KEY>`. `<CONNECTION>` and `<KEY>` are in upper case, and
a `-`, a `.` or a space becomes `_`. Name each variable in the `env` grant
of the member. On Kubernetes, put the variables in the `cloacina-tenant-env`
Secret of the tenant (see [Give the agents of a tenant their provider
credentials](../../how-to/service/deploy-an-execution-agent-fleet/#give-the-agents-of-a-tenant-their-provider-credentials)).

- A missing variable, or a variable that the `env` grant does not name, fails
  the task or the poll. The message names the variable. It never holds a
  value.
- Before the member sends the request, the value goes into the URL or the
  header. An error message names only the method and the host. It does not
  name the path or the query, because a URL can hold a secret (for example,
  a webhook URL).

### Grants

| Grant | Needed for |
|---|---|
| `http = ["<host>"]` or `["<host>:<port>"]` | Each member. The host of `url`. Without it, the request fails and nothing is sent. |
| `env = ["HTTP_<CONNECTION>_<KEY>"]` | Each `${KEY}` that the member uses. |
| `fs = ["rw:<output_dir>"]` | `request` with an `output_dir`. |

### Limits

- HTTPS works to a host with a certificate from a public certificate
  authority. If a private certificate authority signs the certificate, the
  call fails with a TLS error until the process that runs the provider trusts
  that authority. Set `--extra-ca-bundle` on the server, the agent and the
  compiler. For an embedded runner, see
  [A private CA for WASM providers](../../how-to/service/transport-security/#a-private-ca-for-wasm-providers---extra-ca-bundle).
- The body of a request is plain text from the config or the context. There
  is no template language: a task before the member builds the body.

### Example

```rust
#[workflow(name = "notify_deploy")]
pub mod notify_deploy {
    use super::*;

    constructor!(
        id = "post_event",
        from = "cloacina-provider-http@0.1.1",
        constructor = "request",
        config = {
            connection = "ops",
            method = "POST",
            url = "https://hooks.example.com/services/${WEBHOOK_PATH}",
            headers = "Content-Type: application/json",
            body = "{\"text\": \"deploy finished\"}",
            accepted_statuses = "",
            timeout_ms = 10000,
            output_dir = ""
        },
        grants = { http = ["hooks.example.com"], env = ["HTTP_OPS_WEBHOOK_PATH"] },
    );
}

#[trigger(
    on = "notify_deploy",
    poll_interval = "30s",
    from = "cloacina-provider-http@0.1.1",
    constructor = "url_matches",
    config = {
        connection = "ops",
        method = "GET",
        url = "https://status.example.com/api/deploy",
        headers = "Authorization: Bearer ${TOKEN}",
        body = "",
        timeout_ms = 5000,
        status = 0,
        json_pointer = "/deploy/state",
        json_value = "finished",
        once = true
    },
    grants = { http = ["status.example.com"], env = ["HTTP_OPS_TOKEN"] },
)]
pub struct DeployFinished;
```

In Python:

```python
import cloaca

cloaca.constructor(
    id="post_event",
    from_="cloacina-provider-http@0.1.1",
    constructor="request",
    config={
        "connection": "ops",
        "method": "POST",
        "url": "https://hooks.example.com/services/${WEBHOOK_PATH}",
        "headers": "Content-Type: application/json",
        "body": '{"text": "deploy finished"}',
        "accepted_statuses": "",
        "timeout_ms": 10000,
        "output_dir": "",
    },
    grants={"http": ["hooks.example.com"], "env": ["HTTP_OPS_WEBHOOK_PATH"]},
)
```

The agents of the tenant need `HTTP_OPS_WEBHOOK_PATH` and `HTTP_OPS_TOKEN`.

## `cloacina-provider-slack`

Use it to post a message to a Slack channel. The member calls the Slack Web
API method `chat.postMessage` with a bot token.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `post_message` | task | `connection`, `api_url`, `channel`, `text`, `timeout_ms`, `retry_on_429` | `message_text`, `message_blocks` | `channel`, `ts` |

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `connection` | string | The name of the connection. It selects the token variable. Letters, digits, `_`, `-` and `.`. |
| `api_url` | string | The base URL of the Slack Web API. Empty: `https://slack.com/api`. A test sets the URL of a local test server. |
| `channel` | string | The channel ID, for example `C0123456789`, or the channel name. The bot must be a member of the channel. |
| `text` | string | The message text. Empty is permitted when the param `message_blocks` gives blocks. |
| `timeout_ms` | integer | The time limit in milliseconds. `0`: the default of the host. |
| `retry_on_429` | boolean | `true` retries the task after a 429, `false` (the default) does not. See [A 429 answer](#a-429-answer-and-retry_on_429). |
| `message_text` | string, optional | The text for one run, in place of `text`. |
| `message_blocks` | JSON array or string, optional | The Block Kit blocks of the message: a JSON array of block objects, or a string that holds the array. With blocks, Slack shows the text only in notifications. |

A task before the member can set `message_text` and `message_blocks` in the
context.

### What `post_message` puts in the context

| Key | Value |
|---|---|
| `channel` | The ID of the channel that Slack gives. |
| `ts` | The timestamp of the message. It is the ID of the message in the channel. |

### Errors

- Slack sends status 200 with `"ok": false` for most errors. The member
  reads the body and fails the task with the error code of Slack, for
  example ``Slack error `channel_not_found` ``. When Slack names a missing
  scope, the message names it too.
- A 429 fails with the wait of its `Retry-After` header. With
  `retry_on_429` false (the default) the engine does not retry the task; with `true` it
  retries the task after the `Retry-After` time. Another status from 400 to 599 fails with the
  status and the first 256 bytes of the body.
- The member does not retry. The retry policy of the task decides.

### Environment variables

The bot token is the value of `SLACK_<CONNECTION>_TOKEN`. `<CONNECTION>` is
in upper case, and a `-`, a `.` or a space becomes `_`. For example, the
connection `alerts-eu` reads `SLACK_ALERTS_EU_TOKEN`. Name the variable in
the `env` grant of the member. The token needs the scope `chat:write`.

A missing variable, or a variable that the `env` grant does not name, fails
the task before a request. The message names the variable. It never holds
the token.

### Grants

| Grant | Needed for |
|---|---|
| `http = ["slack.com"]` | The Slack Web API. With a different `api_url`, the host of that URL. |
| `env = ["SLACK_<CONNECTION>_TOKEN"]` | The bot token. |

### Example

```rust
#[workflow(name = "alert_ops")]
pub mod alert_ops {
    use super::*;

    constructor!(
        id = "post_alert",
        from = "cloacina-provider-slack@0.1.1",
        constructor = "post_message",
        config = {
            connection = "ops",
            api_url = "",
            channel = "C0123456789",
            text = "The nightly load failed",
            timeout_ms = 10000
        },
        grants = { http = ["slack.com"], env = ["SLACK_OPS_TOKEN"] },
    );
}
```

In Python:

```python
import cloaca

cloaca.constructor(
    id="post_alert",
    from_="cloacina-provider-slack@0.1.1",
    constructor="post_message",
    config={
        "connection": "ops",
        "api_url": "",
        "channel": "C0123456789",
        "text": "The nightly load failed",
        "timeout_ms": 10000,
    },
    grants={"http": ["slack.com"], "env": ["SLACK_OPS_TOKEN"]},
)
```

The agents of the tenant need `SLACK_OPS_TOKEN`.

## `cloacina-provider-pagerduty`

Use it to open and resolve PagerDuty incidents. The members send events to
the PagerDuty Events API v2 with the routing key of a service integration.

| Member | Kind | Config | Params (context in) | Context out |
|---|---|---|---|---|
| `trigger_incident` | task | `connection`, `events_url`, `summary`, `source`, `severity`, `dedup_key`, `timeout_ms`, `retry_on_429` | `incident_summary`, `incident_dedup_key`, `incident_details` | `dedup_key` |
| `resolve_incident` | task | `connection`, `events_url`, `dedup_key`, `timeout_ms`, `retry_on_429` | `incident_dedup_key` | `dedup_key` |

### Config and params

| Name | Type | Meaning |
|---|---|---|
| `connection` | string | The name of the connection. It selects the routing key variable. Letters, digits, `_`, `-` and `.`. |
| `events_url` | string | The URL of the Events API. Empty: `https://events.pagerduty.com/v2/enqueue`. A test sets the URL of a local test server. |
| `summary` | string | `trigger_incident`: the summary of the incident. PagerDuty keeps 1024 characters; the member cuts a longer summary. |
| `source` | string | `trigger_incident`: the host or the service that has the problem. |
| `severity` | string | `trigger_incident`: `critical`, `error`, `warning` or `info`. |
| `dedup_key` | string | The dedup key of the incident, at most 255 characters. `trigger_incident`: empty lets PagerDuty make a key. `resolve_incident`: the key to resolve. |
| `timeout_ms` | integer | The time limit in milliseconds. `0`: the default of the host. |
| `retry_on_429` | boolean | `true` retries the task after a 429, `false` (the default) does not. See [A 429 answer](#a-429-answer-and-retry_on_429). |
| `incident_summary` | string, optional | `trigger_incident`: the summary for one run, in place of `summary`. |
| `incident_dedup_key` | string, optional | The dedup key for one run, in place of `dedup_key`. |
| `incident_details` | JSON object, optional | `trigger_incident`: the custom details of the incident. |

`resolve_incident` needs a dedup key from `dedup_key` or from
`incident_dedup_key`. With neither, the task fails before a request.

### The dedup key

PagerDuty groups the events that have the same dedup key into one incident.
Both members put the `dedup_key` of the answer of PagerDuty in the context.

- To trigger and resolve one incident with a fixed key, give the same
  `dedup_key` to both members. The two members can be in different
  workflows.
- To resolve the key that PagerDuty made, put a task between the members.
  The task copies `dedup_key` to `incident_dedup_key`. The member does not
  read `dedup_key` from the context, so a second `trigger_incident` in a
  workflow does not use the key of the first.

### Errors

- PagerDuty sends a status from 400 to 499 for an event that it does not
  accept. The member fails the task with the message and the errors of
  PagerDuty, for example `PagerDuty rejected the event (HTTP 400): Event
  object is invalid: ...`.
- A 429 fails with the wait of its `Retry-After` header. With
  `retry_on_429` false (the default) the engine does not retry the task; with `true` it
  retries the task after the `Retry-After` time. A status from 500 to 599 fails with the
  status and the first 256 bytes of the body.
- The members do not retry. The retry policy of the task decides.

### Environment variables

The routing key is the value of `PAGERDUTY_<CONNECTION>_ROUTING_KEY`.
`<CONNECTION>` is in upper case, and a `-`, a `.` or a space becomes `_`.
For example, the connection `db-oncall` reads
`PAGERDUTY_DB_ONCALL_ROUTING_KEY`. Name the variable in the `env` grant of
the member. The routing key is the integration key of an Events API v2
integration of a PagerDuty service.

A missing variable, or a variable that the `env` grant does not name, fails
the task before a request. The message names the variable. It never holds
the routing key.

### Grants

| Grant | Needed for |
|---|---|
| `http = ["events.pagerduty.com"]` | The Events API. With a different `events_url`, the host of that URL. |
| `env = ["PAGERDUTY_<CONNECTION>_ROUTING_KEY"]` | The routing key. |

### Example

```rust
#[workflow(name = "page_oncall")]
pub mod page_oncall {
    use super::*;

    constructor!(
        id = "page",
        from = "cloacina-provider-pagerduty@0.1.1",
        constructor = "trigger_incident",
        config = {
            connection = "db-oncall",
            events_url = "",
            summary = "The nightly load failed",
            source = "etl-runner",
            severity = "error",
            dedup_key = "nightly-load",
            timeout_ms = 10000
        },
        grants = { http = ["events.pagerduty.com"], env = ["PAGERDUTY_DB_ONCALL_ROUTING_KEY"] },
    );
}

#[workflow(name = "clear_page")]
pub mod clear_page {
    use super::*;

    constructor!(
        id = "resolve",
        from = "cloacina-provider-pagerduty@0.1.1",
        constructor = "resolve_incident",
        config = {
            connection = "db-oncall",
            events_url = "",
            dedup_key = "nightly-load",
            timeout_ms = 10000
        },
        grants = { http = ["events.pagerduty.com"], env = ["PAGERDUTY_DB_ONCALL_ROUTING_KEY"] },
    );
}
```

In Python:

```python
import cloaca

cloaca.constructor(
    id="page",
    from_="cloacina-provider-pagerduty@0.1.1",
    constructor="trigger_incident",
    config={
        "connection": "db-oncall",
        "events_url": "",
        "summary": "The nightly load failed",
        "source": "etl-runner",
        "severity": "error",
        "dedup_key": "nightly-load",
        "timeout_ms": 10000,
    },
    grants={"http": ["events.pagerduty.com"], "env": ["PAGERDUTY_DB_ONCALL_ROUTING_KEY"]},
)
```

The agents of the tenant need `PAGERDUTY_DB_ONCALL_ROUTING_KEY`.
