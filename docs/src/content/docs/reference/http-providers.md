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
| `request` | task | `connection`, `method`, `url`, `headers`, `body`, `accepted_statuses`, `timeout_ms`, `output_dir` | `request_body`, `request_path` | `status`, `headers`, `body_len`, `body` or `body_path`, `json` |
| `url_matches` | trigger | `connection`, `method`, `url`, `headers`, `body`, `timeout_ms`, `status`, `json_pointer`, `json_value`, `once` | none | `status`, `body`, `value` |

Give each config field. Give an empty string for a text field that you do
not use, and `0` for a number that you do not use.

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
with the wait of its `Retry-After` header. The member does not retry: the
retry policy of the task decides. The member does not follow a redirect
(3xx): it is a response.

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
  authority. A host with a private or self-signed certificate fails with a
  TLS error: the host has no way to add a trusted root.
- The body of a request is plain text from the config or the context. There
  is no template language: a task before the member builds the body.

### Example

```rust
#[workflow(name = "notify_deploy")]
pub mod notify_deploy {
    use super::*;

    constructor!(
        id = "post_event",
        from = "cloacina-provider-http@0.1.0",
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
    from = "cloacina-provider-http@0.1.0",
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
    from_="cloacina-provider-http@0.1.0",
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
