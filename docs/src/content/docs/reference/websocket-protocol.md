---
title: "WebSocket Protocol Reference"
description: "Reference for Cloacina's WebSocket endpoints and message formats"
sidebar:
  order: 36
  label: "WebSocket Protocol"
---

The server (`cloacina-server`) has three WebSocket endpoints:

| Endpoint | Purpose | Frame type |
|---|---|---|
| `GET /v1/ws/accumulator/{name}` | An external producer pushes events into an accumulator of a computation graph | Binary (JSON payload) |
| `GET /v1/ws/reactor/{name}` | An operator sends commands (fire, pause, resume) to a reactor and reads its state | Text (JSON) |
| `GET /v1/ws/delivery/{recipient}` | A recipient gets the outbox deliveries for `{recipient}`, at least once | Text (JSON, versioned envelope) |

The base URL is `ws://host:port`, or `wss://` behind a TLS termination. The
[HTTP API specification](../http-api-spec/operations/tags/websockets/) has the
upgrade requests. Each message variant has a JSON Schema: see
[Message Schemas](#message-schemas).

## Authentication

The server checks the HTTP upgrade request before it changes the connection
to a WebSocket. A request gives one of these two credentials:

| Method | Header or parameter | Use |
|---|---|---|
| API key | `Authorization: Bearer clk_...` | A server-to-server client that controls the headers |
| Single-use ticket | `?token=<ticket>` | A browser, which cannot set a header on an upgrade request |

The value of `?token=` is always a ticket. The server never accepts an API key
in the query string. Before the upgrade, the server does these steps:

1. It reads the credential. A `Bearer ` (or `bearer `) value in the `Authorization` header goes first. If there is no such header, the server reads the ticket from `?token=`.
2. For an API key, it hashes the key with SHA-256. It looks in the key cache (256 entries, 30-second time to live), and then in the database.
3. For a ticket, it consumes the ticket from the database. Each server replica can consume a ticket that any replica issued.
4. It checks the permission of the route, as for a REST route:
   - `/v1/ws/accumulator/{name}` needs `accumulators.inject` (role `write` or `admin`).
   - `/v1/ws/reactor/{name}` needs `graphs.read` to connect (role `read`, `write` or `admin`).
   - `/v1/ws/delivery/{recipient}` needs the permission of the kind of recipient: `agent:<id>` needs `agent.act`, `exec_events:<id>` needs `executions.read`, and `ops_metrics:<scope>` needs `ops.read`.
5. It checks the authorization policy of the endpoint (tenant scope, lists of allowed keys).

### WebSocket Ticket Flow

`POST /v1/auth/ws-ticket` with a Bearer API key returns
`{"ticket": "<uuid>", "expires_in_seconds": 60}`. Give the ticket as the
`?token=` parameter of the upgrade. Then the API key does not appear in a URL.

The first upgrade that gives the ticket consumes it. The ticket has the
identity and the permissions of the key that got it, and no `clk_` prefix. A
ticket from one server replica works on each replica. The ticket can appear in
access logs, but it is single use and expires after 60 seconds.

### Authorization Policies

Each accumulator and reactor endpoint gets an authorization policy at its
registration. `allow_all_authenticated` (the single-tenant default) lets each
valid key connect. `allowed_tenants` allows only the keys of the named
tenants. `allowed_producers` (accumulator) and `allowed_operators` (reactor)
allow only the named API key IDs. A policy always allows a platform admin key.
A reactor policy can also limit a key to some operations
(`operation_permissions`).

## Connection errors

If a check fails, the server sends an HTTP error response in the
[error envelope](../api-error-envelope/), not a WebSocket close frame. The
server counts each refused upgrade in `cloacina_ws_auth_failures_total`, with
a `reason` label. The `reason` is not in the response body.

| Response | `reason` label | Cause |
|---|---|---|
| `401 unauthorized` | `not_authorized` | No Bearer header and no `?token=` |
| `401 unauthorized` (or `401 key_expired`) | `invalid_key` | The Bearer API key is not known, is revoked or has expired |
| `401 unauthorized` | `ticket_expired` | The ticket is used, expired or not known |
| `403 insufficient_permissions` | `not_authorized` | The role of the key does not hold the permission of the route |
| `403 endpoint_access_denied` | `tenant_mismatch` | The policy of the accumulator or the reactor does not allow the key |
| `403 recipient_access_denied` | | The key may not subscribe to the delivery recipient (see the [recipient table](#recipients-who-may-subscribe)) |

Do not retry a `401` or a `403` with the same credential. Get a new ticket, or
make sure that the key is valid.

If all checks pass, the server responds with `101 Switching Protocols`. On a
server with `--single-trust`, an
accumulator endpoint can answer `307 Temporary Redirect` instead, when another
server replica owns the reactor of the accumulator. The `Location` header
gives the URL of the same endpoint on that replica. Connect to that URL. The
connection then stays on that replica. If the owner replica has not published
its address, the server accepts the connection and forwards each frame through
the durable outbox.

On a server without single trust the reactors run on agents: any replica
accepts the connection, and there is no redirect.

### After the upgrade

The server answers WebSocket ping frames with pong frames. It sends no
heartbeats of its own, except while a frame waits for a full accumulator (see
[Accumulator Endpoint Messages](#accumulator-endpoint-messages)). Send a close
frame before you close the TCP connection.

| Close code | Endpoint | Meaning |
|---|---|---|
| `1000` | Each (sent by the client) | Normal closure |
| `4404` | Accumulator | The accumulator is not registered (the graph is not loaded), or the replica that owns it cannot be reached |
| `4400` | Delivery | The client frame is JSON that the server cannot parse |
| `4426` | Delivery | The `hello` frame has a `protocol_version` that the server does not support |

The server does not connect again for the client. After `4404`, make sure
that `GET /v1/health/accumulators` lists the accumulator, then connect again.
After another close, connect again with exponential backoff (start at 100 ms,
use a maximum of 30 s).

The WebSocket endpoints have no rate limit. To limit connections and message
rates, put a reverse proxy in front of them.

## Accumulator Endpoint Messages

The accumulator endpoint only receives data. The server forwards each event to
all accumulators with that name in the tenant of the key.

- The server accepts only **binary** frames. It ignores a text frame and logs
  a warning.
- The payload is JSON. The server forwards the bytes without change. The
  accumulator deserializes the JSON into its declared boundary type, by the
  `serde` field names of the Rust struct (snake_case by default).
- The server sends no acknowledgment for a successful event.
- If the server cannot forward the event, it sends close frame `4404` with the
  reason `accumulator '{name}' not registered` or
  `accumulator '{name}' not reachable`, and closes the connection.
- **Backpressure:** If the internal channel of an accumulator is full, the
  server holds the frame until there is room. During this wait it reads no
  other frame, so the sends of the client slow down, and it answers no ping. It
  sends a ping to the client each 10 seconds. The server drops no frame. If the
  accumulator stops during the wait, the client gets the close frame `4404`.

On a server without single trust, the accumulator runs on an agent. The server
looks for the name in the tenant of the key. It writes each binary frame to
the outbox as a packet for the owner agent of the reactor, in the order of the
frames. A frame for a reactor with no owner waits for one. The server drops no
frame.

The worker on the agent drops a frame over `--reactor-value-max-bytes`
(8 KiB by default) and counts it in
`cloacina_accumulator_values_over_limit_total{at="socket"}`. The server
cannot hand over a frame when the outbox write fails, or when no reactor of
the tenant has the accumulator any more. Such a frame closes the connection with `4404` and the
reason `accumulator '{name}' not reachable`.

## Reactor Endpoint Messages

The client sends each command as a text frame with JSON. The server sends
exactly one JSON response to each command, as a text frame.

| Command | JSON | Effect |
|---|---|---|
| Force Fire | `{"command": "force_fire"}` | Run the graph now, with no check of the firing conditions |
| Fire With | `{"command": "fire_with", "cache": {...}}` | Run the graph with the given input cache |
| Get State | `{"command": "get_state"}` | Return the current input cache |
| Pause | `{"command": "pause"}` | Stop the fires of the reactor. The reactor continues to receive boundaries. |
| Resume | `{"command": "resume"}` | Start the fires of a paused reactor again |

In `fire_with`, `cache` maps each source name to the serialized boundary of
that source, as an array of byte values (integers from 0 to 255).

| Response | JSON | Meaning |
|---|---|---|
| Fired | `{"type": "fired"}` | The reactor fired the graph |
| State | `{"type": "state", "cache": {...}}` | The current input cache: each value is a string form of the cached boundary |
| Paused | `{"type": "paused"}` | The reactor is paused |
| Resumed | `{"type": "resumed"}` | The reactor is not paused |
| Error | `{"type": "error", "message": "..."}` | The command failed |

On a server without single trust, the reactor runs on an agent. `state` is the
last cache that the owner agent reported. A fire, a pause or a resume is a
packet for the owner agent. `fired`, `paused` and `resumed` say that the
server has sent the command, not that the reactor has done it.

:::note
Only this WebSocket endpoint pauses and resumes a reactor. The REST API has a
manual fire and read-only routes, but no pause or resume route. The REST API
also has no route for the subscriptions of a workflow to a reactor. The runner
API manages them: `subscribe_workflow_to_reactor`,
`unsubscribe_workflow_from_reactor` and `list_reactor_subscriptions` in Rust,
and the same methods in the `cloaca` Python package.
:::

### Per-Command Authorization

The server checks each command two times:

1. The role check. A `force_fire`, `fire_with`, `pause` or `resume` command needs `reactors.operate` (role `write` or `admin`). Without it, the response is `{"type": "error", "message": "insufficient permissions: this command needs reactors.operate"}`, and the server writes a `denied` audit row.
2. The policy check. The policy of the reactor can allow a key only some operations. A refused operation gets an error response, for example `operation ForceFire not permitted on reactor 'price_signal'`.

The connection stays open. The server refuses only that command. A key of role
`read` can still send `get_state`. The server writes an audit row for each
fire, pause and resume that succeeds. JSON that is not valid, an unknown
command, or a reactor with no handle also gets an error response.

## Delivery Endpoint

The server writes each message to a transactional outbox in its database. A
relay reads the outbox and pushes each row over the WebSocket of the
connection for `{recipient}`. Each frame in the two directions has a
**versioned envelope** with a `protocol_version` field (now `1`).

The server takes the tenant from the key, and sends only the outbox rows of
that tenant. A key with no tenant that is not a platform admin key gets
`403 tenant_access_denied`. A recipient of an unknown kind gets
`403 insufficient_permissions`.

### Recipients: Who May Subscribe

The server checks the recipient against the key before the upgrade. A ticket
carries the ID of the key that got it, so the check is the same for a ticket
and a Bearer key.

| Recipient | Carries | Who may subscribe | A second subscriber |
|---|---|---|---|
| `agent:<agent_id>` | The work packets of one fleet agent | Only the key that registered that agent. The server refuses a key of another tenant, another key of the same tenant, a platform admin key, and an agent ID that is not registered. | Replaces the first. An agent that connects again takes over from its old connection. |
| `exec_events:<execution_id>` | The events of one workflow execution | A key with a tenant, or a platform admin key. The connection receives only the rows of its own tenant, so the ID of an execution of another tenant gives an empty stream. | Connects next to the first. Each connected subscriber of the tenant receives each event, and the first `ack` settles the row. |
| `ops_metrics:<scope>` | Operations snapshots, which the outbox does not store | A key that holds `ops.read`. The key receives the view of its own tenant. | Connects next to the first. Each connection receives each snapshot. |
| Any other recipient | — | No key. Only the server reads the rows of other recipients (alert notices, accumulator events). | — |

### Frames

The first frame from the server is `welcome`. `max_known_id` is only a hint
for the size of a deduplication window. A server of version 1 sends `0`.

```json
{"type": "welcome", "protocol_version": 1, "max_known_id": 0}
```

Each next frame is a `push`: one outbox row for this recipient.
`payload_b64` holds the raw payload bytes in base64. `kind` names the inner
format. Execution events are JSON.

```json
{"type": "push", "protocol_version": 1, "id": 42, "kind": "execution_event",
 "recipient": "exec_events:f47ac10b-58cc-4372-a567-0e02b2c3d479",
 "tenant_id": null, "payload_b64": "eyJldmVudF90eXBlIjoi..."}
```

After it connects, a client *should* send `hello` with its version. A server
of version 1 ignores `since_id`. When the client has processed a `push`, it
acknowledges the row by its ID:

```json
{"type": "hello", "protocol_version": 1, "since_id": null}
{"type": "ack", "protocol_version": 1, "id": 42}
```

- A change that is not backward compatible increases `protocol_version`. An
  unsupported version in `hello` gets close code `4426`, so an SDK with a
  different version fails clearly.
- An ack is **idempotent**: a second ack, or an ack of an unknown row, has no
  effect.
- An ack applies only to a row for the recipient and the tenant of the
  connection. The server counts an ack of another row in
  `cloacina_delivery_refused_acks_total`.
- When the server sends the work packet of an evicted agent to another agent,
  an ack from the old agent does not apply.

### Reactor Frames of an Agent

An agent that runs a reactor sends three more frames on its `agent:<agent_id>`
connection. The server takes each one only from the owner agent of the
reactor at `epoch`.

| Frame | Fields | Answer |
|---|---|---|
| `reactor_checkpoint` | `reactor_name`, `epoch`, `version` (the agent's count of its checkpoints), `state` (base64 of all the state of the reactor and its accumulators), `firings` (the firings since the checkpoint before; each has `reactor`, `payload` and `fired_at_unix_ms`) | `reactor_checkpoint_stored` or `reactor_checkpoint_refused` |
| `reactor_status` | `reactor_name`, `epoch`, `status` (JSON text: the health, the counters and the state that the reactor API shows) | None |
| `reactor_metrics` | `reactor_name`, `epoch`, `metrics` (JSON text: the increases of the counters, the values of the gauges and the observations of the histograms since the frame before) | None |

```json
{"type": "reactor_checkpoint", "protocol_version": 1, "reactor_name": "price_signal",
 "epoch": 2, "version": 17, "state": "eyJyZWFjdG9ycyI6..."}
{"type": "reactor_checkpoint_stored", "protocol_version": 1,
 "reactor_name": "price_signal", "epoch": 2, "version": 17}
{"type": "reactor_checkpoint_refused", "protocol_version": 1,
 "reactor_name": "price_signal", "epoch": 1}
```

`reactor_checkpoint_stored` gives the version that the server stores now. The server
sends `reactor_checkpoint_refused` to an agent that is not the owner at that
epoch: it stored nothing, and the agent stops the reactor. An agent sends
again a checkpoint that has no answer, or whose answer gives an older
version. See
[Reactors on agents](../../explanation/service/execution-agent-fleet/#reactors-on-agents).

### Delivery Semantics: At Least Once, and Resync

Delivery is **at least once**. A recipient can receive the same `push` more
than one time when it disconnects and connects again. The recipient must
remove duplicates by `id`.

At each connection, the server sets each `delivered` row of the
`(recipient, tenant)` with no ack back to `pending`. It then wakes the relay,
which pushes them again. There are no special resync frames: after `welcome`,
the `push` frames include the backlog with no ack.

A sweeper also delivers again each row that stays `delivered` longer than a
time limit (60 s by default) after its last delivery. A fleet agent acks a
work packet when the work ends, which can be after that limit. The heartbeat
of the agent renews the lease of its rows. Thus the sweeper does not deliver
them again while the agent is alive.

**Backpressure:** Each connection has a bounded push channel. When the channel
is full, the rows stay `pending` in the outbox. The server delivers them when
the client catches up. The server drops nothing, which is different from the
accumulator endpoint.

For `exec_events`, the server marks a row `delivered` when at least one
connected subscriber receives it. A subscriber that connects later, or whose push channel is
full at that time, does not get that row unless the server delivers it again.

### Execution-Events Subscription

`cloacinactl execution events <id> --follow` does these steps:

1. It sends `POST /v1/auth/ws-ticket` to get a single-use ticket.
2. It connects to `wss://host/v1/ws/delivery/exec_events%3A<execution_id>?token=<ticket>`. The server accepts `:` and its percent-encoded form `%3A`.
3. It reads the `push` frames, and decodes the base64 of `payload_b64` into a JSON execution event.
4. It sends an `ack` for each frame, by `id`.

The connection stays open after the execution ends. Close it on the client
side when a terminal event arrives.

### Operations Snapshot

A `push` frame on `ops_metrics:global` has the kind `ops_metrics`. Its payload
is one JSON snapshot. While the recipient has a subscriber, the server sends a
snapshot each 5 seconds. Only the newest snapshot is of use. When the server
cannot read a part, that part keeps its last value. When the part has no value
yet, the server sends no snapshot.

| Field | Content |
|---|---|
| `server.alive` | `true`: the server process is up. |
| `server.ready` | `true`: the database answers, and no computation graph of this view has crashed. |
| `server.reason` | Why the server is not ready, or `null`. |
| `server.tasks_run_in_process` | `true`: the server runs each task in its own process, so a tenant needs no agent. `false`: each task goes to the agent fleet, so with no agent the tasks of a tenant wait. |
| `compiler` | The build queue, in the shape of `GET /v1/compiler/status`. |
| `fleet` | The agents of this view, in the shape of the agents of `GET /v1/agents`. |
| `reconciler` | `status` (`ok` or `errors`), `built`, `failed` and `last_built_at`. |
| `ts` | The time of the snapshot (RFC 3339). |

`server.tasks_run_in_process` is `true` only on a server with `--single-trust`
whose default executor is `default`. A server from before this field sends a
snapshot with no `server.tasks_run_in_process`. A client must ignore a field
that it does not know.

```json
{"server": {"alive": true, "ready": true, "reason": null, "tasks_run_in_process": false},
 "compiler": {"status": "idle", "pending": 0, "building": 0, "seconds_since_heartbeat": 3,
              "last_success_at": null, "last_failure_at": null},
 "fleet": [],
 "reconciler": {"status": "ok", "built": 0, "failed": 0, "last_built_at": null},
 "ts": "2026-12-16T10:00:00+00:00"}
```

## Message Schemas

This documentation site serves a JSON Schema (draft 2020-12) for each message
variant. The repository has them in `docs/public/schemas/ws/`:

| Schema | Covers |
|---|---|
| [`delivery-server-message.schema.json`](../../schemas/ws/delivery-server-message.schema.json) | `welcome`, `push`, `reactor_checkpoint_stored`, `reactor_checkpoint_refused` |
| [`delivery-client-message.schema.json`](../../schemas/ws/delivery-client-message.schema.json) | `hello`, `ack`, `reactor_checkpoint`, `reactor_status`, `reactor_metrics` |
| [`reactor-command.schema.json`](../../schemas/ws/reactor-command.schema.json) | `force_fire`, `fire_with`, `get_state`, `pause`, `resume` |
| [`reactor-response.schema.json`](../../schemas/ws/reactor-response.schema.json) | `fired`, `state`, `paused`, `resumed`, `error` |

Accumulator frames have no fixed schema. The payload is JSON in the shape of
the registered boundary type, in a binary frame.

## Example Client Code

Get a ticket from `POST /v1/auth/ws-ticket` before each connection. This
Python example sends events to an accumulator as binary frames:

```python
import asyncio
import json
import os
import websockets

async def send_events():
    ticket = os.environ["TICKET"]
    uri = f"ws://localhost:8080/v1/ws/accumulator/orderbook?token={ticket}"
    async with websockets.connect(uri) as ws:
        for i in range(10):
            event = {"best_bid": 100.0 + i * 0.01, "best_ask": 100.05 + i * 0.01}
            await ws.send(json.dumps(event).encode("utf-8"))

asyncio.run(send_events())
```

Use [websocat](https://github.com/vi/websocat) for interactive tests. The
accumulator endpoint needs binary frames, so give `--binary` there:

```bash
echo '{"best_bid": 100.10, "best_ask": 100.15}' | \
  websocat --binary "ws://localhost:8080/v1/ws/accumulator/orderbook?token=${TICKET}"

# Reactor session: type {"command": "get_state"}, then other commands
websocat "ws://localhost:8080/v1/ws/reactor/price_signal?token=${TICKET}"
```
