---
title: "WebSocket Protocol Reference"
description: "Reference for Cloacina's WebSocket endpoints and message formats"
sidebar:
  order: 36
  label: "WebSocket Protocol"
---

The server (`cloacina-server`) has three WebSocket endpoints:

- The **accumulator** endpoint lets an external producer push events into an accumulator of a computation graph.
- The **reactor** endpoint lets an operator send manual commands (fire, pause, resume) to a reactor and read its state.
- The **delivery** endpoint streams deliveries from the transactional outbox of the server to a named recipient, at least once. `cloacinactl execution events --follow` and the SDK subscribers get execution events through it.

Each endpoint authenticates the HTTP upgrade request before the server changes the connection to a WebSocket.

This documentation site publishes a JSON Schema for each message variant. See [Message Schemas](#message-schemas).

## Endpoint Overview

| Endpoint | Purpose | Frame type |
|---|---|---|
| `GET /v1/ws/accumulator/{name}` | Push events to a named accumulator | Binary (JSON payload) |
| `GET /v1/ws/reactor/{name}` | Send commands to a named reactor | Text (JSON) |
| `GET /v1/ws/delivery/{recipient}` | Subscribe to the outbox deliveries for `{recipient}` | Text (JSON, versioned envelope) |

**Base URL:** `ws://host:port` (or `wss://` behind a TLS termination)

**Authentication** is necessary on each endpoint. The server checks it during the HTTP upgrade. A request gives one of these two credentials:

| Method | Header or parameter | Example |
|---|---|---|
| API key | `Authorization` header | `Authorization: Bearer clk_a1b2c3...` |
| Single-use ticket | `?token=` | `?token=f47ac10b-58cc-4372-a567-0e02b2c3d479` |

A browser cannot set a header on a WebSocket upgrade request, so a browser client uses a ticket. The value of `?token=` is always a ticket. The server never accepts an API key in the query string. A server-to-server client can use the `Authorization` header.

---

## Connection Lifecycle

### 1. WebSocket Upgrade Handshake

The client sends a standard HTTP/1.1 upgrade request:

```http
GET /v1/ws/accumulator/orderbook?token=f47ac10b-58cc-4372-a567-0e02b2c3d479 HTTP/1.1
Host: localhost:8080
Upgrade: websocket
Connection: Upgrade
Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==
Sec-WebSocket-Version: 13
```

### 2. Authentication Validation

Before the server completes the upgrade, it does these steps:

1. It reads the credential. A `Bearer ` (or `bearer `) value in the `Authorization` header goes first. If there is no such header, the server reads the ticket from `?token=`.
2. For an API key, it hashes the key with SHA-256, looks in the key cache (256 entries, 30-second time to live), and then looks in the database.
3. For a ticket, it consumes the ticket from the database. Each server replica can consume a ticket that any replica issued.
4. It checks the permission of the route, as for a REST route:
   - `/v1/ws/accumulator/{name}` needs `accumulators.inject` (role `write` or `admin`).
   - `/v1/ws/reactor/{name}` needs `graphs.read` to connect (role `read`, `write` or `admin`). A `force_fire`, `fire_with`, `pause` or `resume` command needs `reactors.operate` (role `write` or `admin`). A key of role `read` gets an error response to such a command, and it can still send `get_state`.
   - `/v1/ws/delivery/{recipient}` needs the permission of the kind of recipient: `agent:<id>` needs `agent.act` (role `agent`), `exec_events:<id>` needs `executions.read`, and `ops_metrics:<scope>` needs `ops.read`.
5. It checks the authorization policy of the endpoint (tenant scope, lists of allowed keys).

If a check fails, the server sends an HTTP error response, not a WebSocket close frame, because the upgrade is not complete:

| HTTP Status | Cause |
|---|---|
| `401 Unauthorized` | No credential, an API key that is not valid or is revoked or expired, or a ticket that is used or expired |
| `403 Forbidden` | The role of the key does not hold the permission, or the policy of the endpoint does not allow the key |

### 3. Connection Establishment

If all checks pass, the server responds with `101 Switching Protocols`. The connection is then a WebSocket.

An accumulator endpoint can answer `307 Temporary Redirect` instead. This occurs when another server replica owns the reactor of the accumulator. The `Location` header gives the URL of the same endpoint on that replica. Connect to that URL. The connection then stays on that replica. If the owner replica has not published its address, the server accepts the connection and forwards each frame through the durable outbox.

### 4. Ping/Pong Heartbeat

The web framework of the server answers WebSocket ping frames with pong frames. The server sends no heartbeats of its own. A client can send ping frames as RFC 6455 specifies.

### 5. Graceful Disconnection

Each side can close the connection with a WebSocket close frame (opcode `0x8`). The server logs the disconnection and releases its state for the connection. Send a close frame before you close the TCP connection.

### 6. Close Codes

| Code | Meaning | Sent by |
|---|---|---|
| `1000` | Normal closure | Client |
| `4400` | The client frame is not valid (delivery endpoint: JSON that cannot be parsed) | Server |
| `4404` | The accumulator is not registered, or the replica that owns it cannot be reached | Server |
| `4426` | The `hello` frame has a `protocol_version` that the server does not support (delivery endpoint) | Server |

The server sends `4404` on the accumulator endpoint when the endpoint registry has no accumulator with the name of the URL (the graph is not loaded). `4400` and `4426` apply only to the delivery endpoint.

---

## Accumulator Endpoint Messages

**Endpoint:** `GET /v1/ws/accumulator/{name}`

The accumulator endpoint only receives data. The client sends events. The server forwards each event to all accumulators with that name in the tenant of the key.

### Client to Server: Event Submission

The server accepts only **binary** frames (opcode `0x82`). The server does not forward a text frame (opcode `0x81`). It logs "text frames not supported — send JSON as binary frame" and ignores the frame.

**Payload format:** JSON in the binary frame. The server forwards the bytes without change. The accumulator deserializes the JSON into its declared boundary type (for example `OrderBook`). The field names must be the same as the `serde` field names of the Rust struct (snake_case by default).

**Example JSON payload:**

```json
{"best_bid": 100.10, "best_ask": 100.15}
```

**Binary frame structure (RFC 6455):**

```
Byte 0:    0x82         (FIN=1, opcode=binary)
Byte 1:    0x80 | len   (MASK=1, payload length)
Bytes 2-5: mask_key     (4 random bytes)
Bytes 6+:  payload XOR masked
```

A client frame **must** be masked, as RFC 6455 section 5.3 specifies.

### Server to Client: Responses

The accumulator endpoint sends **no** acknowledgment frames for a successful event. The server logs the number of accumulators that received the event.

If the server cannot forward the event, it sends a **close frame** with a reason:

| Close Code | Reason | Meaning |
|---|---|---|
| `4404` | `accumulator '{name}' not registered` | No accumulator with this name is registered. |
| `4404` | `accumulator '{name}' not reachable` | Another replica owns the accumulator, and the server cannot forward the event to it. |

The server then closes the connection. Do not send more messages on it.

**Backpressure:** If the internal channel of an accumulator is full, the server drops the message. The client gets no signal. The server logs the warning `"accumulator channel full, dropping message"`.

---

## Reactor Endpoint Messages

**Endpoint:** `GET /v1/ws/reactor/{name}`

The reactor endpoint is a JSON command and response interface in both directions. The client sends each command as a text frame. The server sends one JSON result for each command.

### Client to Server: Commands

A command is a text frame that contains JSON. The `"command"` field gives the command type (an internally tagged enum with snake_case variants).

| Command | JSON | Effect |
|---|---|---|
| Force Fire | `{"command": "force_fire"}` | Run the graph now, with no check of the firing conditions |
| Fire With | `{"command": "fire_with", "cache": {...}}` | Run the graph with the given input cache |
| Get State | `{"command": "get_state"}` | Return the current input cache |
| Pause | `{"command": "pause"}` | Stop the fires of the reactor. The reactor continues to receive boundaries. |
| Resume | `{"command": "resume"}` | Start the fires of a paused reactor again |

:::note
Only this WebSocket endpoint pauses and resumes a reactor. The REST API has a manual fire (`POST /v1/health/reactors/{name}/fire`) and read-only routes, but no pause or resume route. The REST API also has no route for the subscriptions of a workflow to a reactor. The runner API manages them: `subscribe_workflow_to_reactor`, `unsubscribe_workflow_from_reactor` and `list_reactor_subscriptions` in Rust, and the same methods in the `cloaca` Python package.
:::

**FireWith cache format:**

The `cache` field maps each source name to an array of byte values (integers from 0 to 255):

```json
{
  "command": "fire_with",
  "cache": {
    "orderbook": [123, 34, 98, 101, 115, 116, 95, 98, 105, 100, 34, 58, 49, 48, 48, 125]
  }
}
```

Each value is the serialized boundary of that source, as a `Vec<u8>`.

### Server to Client: Responses

The server sends exactly one response to each command, as a text frame. The `"type"` field gives the response type (an internally tagged enum with snake_case variants).

| Response | JSON | Meaning |
|---|---|---|
| Fired | `{"type": "fired"}` | The reactor fired the graph |
| State | `{"type": "state", "cache": {...}}` | The current input cache (a map of strings) |
| Paused | `{"type": "paused"}` | The reactor is paused |
| Resumed | `{"type": "resumed"}` | The reactor is not paused |
| Error | `{"type": "error", "message": "..."}` | The command failed |

**State response cache format:**

```json
{
  "type": "state",
  "cache": {
    "orderbook": "{\"best_bid\":100.1,\"best_ask\":100.15}"
  }
}
```

Each value is a string form of the cached boundary data.

### Per-Command Authorization

The server checks each command two times:

1. The role check. A command that changes state needs `reactors.operate`. If the key does not hold it, the response is `{"type": "error", "message": "insufficient permissions: this command needs reactors.operate"}`, and the server writes a `denied` audit row.
2. The policy check. The policy of the reactor can allow a key only some operations. If it refuses the operation, the response is:

```json
{
  "type": "error",
  "message": "operation ForceFire not permitted on reactor 'price_signal'"
}
```

The connection stays open. The server refuses only that command. The server writes an audit row for each fire, pause and resume that succeeds.

---

## Delivery Endpoint

**Endpoint:** `GET /v1/ws/delivery/{recipient}`

The delivery endpoint is the client side of the communication substrate between services (CLOACI-S-0012). The server writes each message to a transactional outbox in its database. A relay reads the outbox and pushes each row over the WebSocket of the connection for `{recipient}`. Each frame in the two directions has a **versioned envelope** with a `protocol_version` field (now `1`).

The authentication is the same as on the other endpoints: a Bearer header or a [single-use ticket](#websocket-ticket-flow) in `?token=`. The kind of recipient sets the permission that the key needs: `agent:<id>` needs `agent.act`, `exec_events:<id>` needs `executions.read`, and `ops_metrics:<scope>` needs `ops.read`. The server refuses a recipient of another kind with `403 insufficient_permissions`. The server takes the tenant from the key, and sends only the outbox rows of that tenant. A key with no tenant that is not a platform admin key gets `403 tenant_access_denied`.

### Recipients: Who May Subscribe

The server checks the recipient against the key before the upgrade. A key that may not open the recipient gets `403` with the code `recipient_access_denied`. A ticket carries the ID of the key that got it, so the check is the same for a ticket and a Bearer key.

| Recipient | Carries | Who may subscribe | A second subscriber |
|---|---|---|---|
| `agent:<agent_id>` | The work packets of one fleet agent | Only the key that registered that agent. The server refuses a key of another tenant, another key of the same tenant, a platform admin key, and an agent ID that is not registered. | Replaces the first. The rows are work for one process. An agent that connects again takes over from its old connection. |
| `exec_events:<execution_id>` | The events of one workflow execution | A key with a tenant, or a platform admin key. The connection receives only the rows of its own tenant, so the ID of an execution of another tenant gives an empty stream. | Connects next to the first. Each connected subscriber of the tenant receives each event, and the first `ack` settles the row. |
| `ops_metrics:<scope>` | Operations snapshots, which the outbox does not store | A key that holds `ops.read`. The key receives the view of its own tenant. | Connects next to the first. Each connection receives each snapshot. |
| Any other recipient | — | No key. Only the server reads the rows of other recipients (alert notices, accumulator events). | — |

### Protocol Versioning

- Each frame has `protocol_version`. The current version is **1**. A change that is not backward compatible increases it.
- The `welcome` frame of the server gives the version that the server uses.
- After it connects, a client *should* send `hello` with its version. If the server does not support the version, it closes the connection with code **`4426`** (`unsupported protocol_version`). Thus an SDK with a different version fails clearly, and does not read frames incorrectly.
- If the server cannot parse a client frame, it closes the connection with code **`4400`**.

### Server to Client: `welcome` and `push`

The first frame on each connection is `welcome`:

```json
{"type": "welcome", "protocol_version": 1, "max_known_id": 0}
```

`max_known_id` is only a hint for the size of a deduplication window. A server of version 1 sends `0`.

Each next frame is a `push`: one outbox row for this recipient.

```json
{
  "type": "push",
  "protocol_version": 1,
  "id": 42,
  "kind": "execution_event",
  "recipient": "exec_events:f47ac10b-58cc-4372-a567-0e02b2c3d479",
  "tenant_id": null,
  "payload_b64": "eyJldmVudF90eXBlIjoi..."
}
```

`payload_b64` holds the raw payload bytes in base64. The producer sets the inner format, and `kind` names it. Execution events are JSON.

### Client to Server: `hello` and `ack`

```json
{"type": "hello", "protocol_version": 1, "since_id": null}
```

`since_id` is a cursor for a later catch-up feature. A server of version 1 ignores it. The server does the resync itself (see below).

When the client has processed a `push`, it acknowledges the row by its ID:

```json
{"type": "ack", "protocol_version": 1, "id": 42}
```

An ack is **idempotent**: an ack of a row that is acked, or of a row that is not known, has no effect.

An ack applies only to a row for the recipient and the tenant of the connection. An ack of another row changes nothing. The server logs it and counts it in `cloacina_delivery_refused_acks_total`. When the server sends the work packet of an evicted agent to another agent, the row belongs to the new agent. An ack from the old agent then does not apply.

### Delivery Semantics: At Least Once, and Resync

Delivery is **at least once**. A recipient can receive the same `push` more than one time when it disconnects and connects again. The recipient must remove duplicates by `id`.

At each connection, the server sets all rows of the `(recipient, tenant)` that are `delivered` and not acked back to `pending`. It then wakes the relay, which pushes them again in the normal way. There are no special resync frames: after `welcome`, the client receives `push` frames, and they include the backlog that is not acked. A sweeper also delivers again each row that stays `delivered` longer than a time limit (60 s by default) after its last delivery. A fleet agent acks a work packet when the work ends, which can be after that limit. The heartbeat of the agent renews the lease of the rows that it works on, so the sweeper does not deliver them again while the agent is alive.

**Backpressure:** Each connection has a bounded push channel. When the channel is full, the rows stay `pending` in the outbox. The server delivers them when the client catches up. The server drops nothing, which is different from the accumulator endpoint.

**Subscribers per recipient:** The [recipient table](#recipients-who-may-subscribe) gives the rule for each kind. `agent:<agent_id>` has one connection for each `(recipient, tenant)`: a new connection takes over, and the channel of the old connection closes. `exec_events:<execution_id>` and `ops_metrics:*` accept more than one connection. Thus two persons, or two browser tabs, of one tenant can follow the same stream. For `exec_events`, a row is delivered when at least one connected subscriber received it. A subscriber that connects later, or whose push channel is full at that time, does not get that row unless the server delivers it again.

### Execution-Events Subscription

This endpoint delivers the events of a workflow execution to this recipient:

```
exec_events:<execution_id>
```

`cloacinactl execution events <id> --follow` does these steps:

1. It sends `POST /v1/auth/ws-ticket` to get a single-use ticket.
2. It connects to `wss://host/v1/ws/delivery/exec_events%3A<execution_id>?token=<ticket>`. The `:` can be percent-encoded as `%3A`. The server accepts the two forms.
3. It reads the `push` frames, and decodes the base64 of `payload_b64` into a JSON execution event.
4. It sends an `ack` for each frame, by `id`.

The connection stays open after the execution ends. Close it on the client side when a terminal event arrives.

More than one client of a tenant can follow the same execution at the same time. Each one receives each event that the server pushes while it is connected. One `ack` settles a row for all of them. An ack of a row that another follower acked has no effect.

---

## Message Schemas

This documentation site serves a JSON Schema (draft 2020-12) for each message variant. The repository has them in `docs/public/schemas/ws/`:

| Schema | Covers |
|---|---|
| [`delivery-server-message.schema.json`](../../schemas/ws/delivery-server-message.schema.json) | `welcome`, `push` |
| [`delivery-client-message.schema.json`](../../schemas/ws/delivery-client-message.schema.json) | `hello`, `ack` |
| [`reactor-command.schema.json`](../../schemas/ws/reactor-command.schema.json) | `force_fire`, `fire_with`, `get_state`, `pause`, `resume` |
| [`reactor-response.schema.json`](../../schemas/ws/reactor-response.schema.json) | `fired`, `state`, `paused`, `resumed`, `error` |

Accumulator frames have no fixed schema. The payload is JSON in the shape of the registered boundary type, in a binary frame.

---

## Error Handling

### Connection-Level Errors

These errors occur during the HTTP upgrade, before the WebSocket exists:

| HTTP Status | JSON Body | Cause |
|---|---|---|
| `401` | `{"error": "missing auth token", "code": "unauthorized"}` | No Bearer header and no `?token=` |
| `401` | `{"error": "invalid bearer token", "code": "unauthorized"}` | The Bearer API key is not known or is revoked |
| `401` | `{"error": "the API key has expired", "code": "key_expired"}` | The `expires_at` of the Bearer API key has passed |
| `401` | `{"error": "invalid or expired WebSocket ticket", "code": "unauthorized"}` | The ticket is used, expired or not known |
| `403` | `{"error": "insufficient permissions", "code": "insufficient_permissions"}` | The role of the key does not hold the permission of the route |
| `403` | `{"error": "not authorized for accumulator 'X'", "code": "endpoint_access_denied"}` | The policy of the accumulator does not allow the key |
| `403` | `{"error": "not authorized for reactor 'X'", "code": "endpoint_access_denied"}` | The policy of the reactor does not allow the key |
| `403` | `{"error": "this key may not open this delivery recipient", "code": "recipient_access_denied"}` | Delivery endpoint: the key may not subscribe to the recipient (see the [recipient table](#recipients-who-may-subscribe)) |

### Message-Level Errors

These errors occur after the WebSocket exists:

| Endpoint | Error | Behavior |
|---|---|---|
| Accumulator | Name not registered | Close frame `4404`, then the server closes the connection |
| Accumulator | Text frame | The server ignores the frame and logs a warning |
| Accumulator | Channel full | The server drops the message and logs a warning |
| Reactor | JSON that is not valid, or an unknown command | Error response: `{"type": "error", "message": "invalid command: ..."}` |
| Reactor | Role or policy refuses the command | Error response. The connection stays open. |
| Reactor | No reactor handle | Error response: `{"type": "error", "message": "no reactor handle for 'X'"}` |
| Delivery | Client frame that cannot be parsed | Close frame `4400`, then the server closes the connection |
| Delivery | `hello` with an unsupported `protocol_version` | Close frame `4426`, then the server closes the connection |

### Reconnection Strategies

The server does not connect again for the client. Use exponential backoff in the client:

1. If the close code is `4404`, the accumulator is not loaded. Make sure that the graph is loaded (`GET /v1/health/accumulators`), then connect again.
2. If the connection closes for another reason, connect again with exponential backoff (start at 100 ms, use a maximum of 30 s).
3. If the upgrade gets `401` or `403`, do not retry with the same credential. Get a new ticket, or make sure that the key is valid.

---

## Authentication

### API Key (Header)

Send the API key in the HTTP upgrade request:

```
Authorization: Bearer clk_a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6
```

Use this method for server-to-server communication, where the client controls the headers.

### WebSocket Ticket Flow

A browser client cannot set a header, so it exchanges its API key for a short-lived, single-use ticket. Then the API key does not appear in a URL.

**Step 1:** Get a ticket through REST. This request needs a Bearer API key:

```http
POST /v1/auth/ws-ticket HTTP/1.1
Authorization: Bearer clk_a1b2c3d4...
```

**Response:**

```json
{
  "ticket": "f47ac10b-58cc-4372-a567-0e02b2c3d479",
  "expires_in_seconds": 60
}
```

**Step 2:** Give the ticket as the `?token=` parameter of the WebSocket upgrade:

```
ws://localhost:8080/v1/ws/accumulator/orderbook?token=f47ac10b-58cc-4372-a567-0e02b2c3d479
```

**Ticket properties:**

- Single use: the first upgrade that gives the ticket consumes it.
- Time to live: 60 seconds from when the server issues it.
- The server stores the ticket in its database. A ticket from one server replica works on each replica.
- The ticket has the identity and the permissions of the key that got it.
- The format is a UUID, with no `clk_` prefix.

The ticket can appear in the access logs of the server and of a proxy. It is single use and expires after 60 seconds.

### Authorization Policies

Each accumulator and reactor endpoint gets an authorization policy at its registration:

- **`allow_all_authenticated`:** Each valid key can connect (the single-tenant default).
- **Tenant scope (`allowed_tenants`):** Only keys of the named tenants can connect.
- **Lists of keys:** Only the named API key IDs can connect (`allowed_producers` for an accumulator, `allowed_operators` for a reactor).
- **Platform admin keys:** A policy always allows a platform admin key.

A reactor policy can also limit a key to some operations (`operation_permissions`). Such a key can connect, but it can send only the permitted commands (for example only `get_state`).

---

## Rate Limiting

The WebSocket endpoints have **no** rate limit. The server accepts messages as fast as the client sends them. These limits apply:

- **Channel backpressure:** Each accumulator has a bounded channel. When the channel is full, the server drops messages.
- **TCP flow control:** Standard TCP backpressure applies if the server cannot process frames fast enough.

If a client sends faster than the graph can run, accumulator messages are lost, and reactor commands wait longer. To limit connections and message rates, put a reverse proxy (for example nginx or Envoy) in front of the WebSocket endpoints.

---

## Example Client Code

The examples read a ticket from the `TICKET` environment variable. Get it from `POST /v1/auth/ws-ticket` before each connection.

### Rust (tokio-tungstenite)

```rust
use futures_util::SinkExt;
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let ticket = std::env::var("TICKET")?;
    let url = format!(
        "ws://localhost:8080/v1/ws/accumulator/orderbook?token={}",
        ticket
    );

    let (mut ws, _response) = connect_async(&url).await?;
    println!("Connected to accumulator");

    // Send a JSON event as a binary frame
    let event = serde_json::json!({"best_bid": 100.10, "best_ask": 100.15});
    let payload = serde_json::to_vec(&event)?;
    ws.send(Message::Binary(payload.into())).await?;
    println!("Sent event");

    // Clean close
    ws.close(None).await?;
    Ok(())
}
```

### Rust: Reactor Commands

```rust
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let ticket = std::env::var("TICKET")?;
    let url = format!(
        "ws://localhost:8080/v1/ws/reactor/price_signal?token={}",
        ticket
    );

    let (mut ws, _) = connect_async(&url).await?;

    // Send a GetState command
    let cmd = serde_json::json!({"command": "get_state"});
    ws.send(Message::Text(cmd.to_string().into())).await?;

    // Read the response
    if let Some(Ok(Message::Text(resp))) = ws.next().await {
        let parsed: serde_json::Value = serde_json::from_str(&resp)?;
        println!("State: {}", serde_json::to_string_pretty(&parsed)?);
    }

    // Force fire
    let cmd = serde_json::json!({"command": "force_fire"});
    ws.send(Message::Text(cmd.to_string().into())).await?;

    if let Some(Ok(Message::Text(resp))) = ws.next().await {
        println!("Response: {}", resp);
    }

    ws.close(None).await?;
    Ok(())
}
```

### Python (websockets library)

```python
import asyncio
import json
import os
import websockets

async def send_events():
    ticket = os.environ["TICKET"]
    uri = f"ws://localhost:8080/v1/ws/accumulator/orderbook?token={ticket}"

    async with websockets.connect(uri) as ws:
        # Send events as binary frames (JSON bytes)
        for i in range(10):
            event = {"best_bid": 100.0 + i * 0.01, "best_ask": 100.05 + i * 0.01}
            await ws.send(json.dumps(event).encode("utf-8"))
            print(f"Sent event {i+1}")

        # Connection closes cleanly when context manager exits

asyncio.run(send_events())
```

### Python: Reactor Commands

```python
import asyncio
import json
import os
import websockets

async def reactor_control():
    ticket = os.environ["TICKET"]
    uri = f"ws://localhost:8080/v1/ws/reactor/price_signal?token={ticket}"

    async with websockets.connect(uri) as ws:
        # Get current state
        await ws.send(json.dumps({"command": "get_state"}))
        resp = json.loads(await ws.recv())
        print(f"Current state: {json.dumps(resp, indent=2)}")

        # Force fire
        await ws.send(json.dumps({"command": "force_fire"}))
        resp = json.loads(await ws.recv())
        print(f"Force fire: {resp}")

        # Pause
        await ws.send(json.dumps({"command": "pause"}))
        resp = json.loads(await ws.recv())
        print(f"Pause: {resp}")

        # Resume
        await ws.send(json.dumps({"command": "resume"}))
        resp = json.loads(await ws.recv())
        print(f"Resume: {resp}")

asyncio.run(reactor_control())
```

### websocat (CLI testing)

Use [websocat](https://github.com/vi/websocat) for interactive tests. The accumulator endpoint needs binary frames, so give `--binary` there:

```bash
# Connect to an accumulator and send a JSON event as a binary frame
echo '{"best_bid": 100.10, "best_ask": 100.15}' | \
  websocat --binary "ws://localhost:8080/v1/ws/accumulator/orderbook?token=${TICKET}"

# Interactive reactor session (text frames)
websocat "ws://localhost:8080/v1/ws/reactor/price_signal?token=${TICKET}"
# Then type commands:
# {"command": "get_state"}
# {"command": "force_fire"}
# {"command": "pause"}
# {"command": "resume"}
```

---

## Wire Format Summary

| Aspect | Accumulator | Reactor |
|---|---|---|
| Direction | Client to server only | Both directions (command and response) |
| Client frame type | Binary (`0x82`) only; the server ignores text | Text (`0x81`) only |
| Client payload | JSON boundary data in a binary frame | JSON `ReactorCommand` |
| Server responses | None (a close frame on an error only) | One JSON `ReactorResponse` for each command |
| Multiplexing | Sent to all accumulators with the same name in the tenant | One reactor for each name |
| Masking | Necessary (RFC 6455) | Necessary (RFC 6455) |
