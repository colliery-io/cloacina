---
title: "05 — WebSocket Event Injection"
description: "Push events into a running computation graph accumulator over a WebSocket connection"
sidebar:
  order: 15
---

In this tutorial, you send events to the `orderbook` accumulator of the `price_signal` graph from [Tutorial 04](../04-packaging/).
The events go through a WebSocket connection to the accumulator endpoint `/v1/ws/accumulator/{name}`.
When the events satisfy the firing criteria of the reactor, the computation graph fires.

## What you learn

- The URL of the accumulator WebSocket endpoint, and its two ways to authenticate: a Bearer header or a single-use ticket
- The wire format: text or binary frames that contain JSON events
- How to open a connection, send events and close the connection with the Python standard library
- How to make sure that the graph fired, with `/v1/health/graphs`
- The reactor WebSocket endpoint for manual commands (`force_fire`, `fire_with`, `get_state`, `pause`, `resume`)

## Prerequisites

- You completed tutorial 04. The `price_signal` graph is loaded and its accumulator is healthy.
- Your API key is in the environment variable `API_KEY`.
- Python 3.9 or later. You do not need other packages.
- `curl`, for health checks.

## Time estimate

10–15 minutes

---

## Background: the accumulator WebSocket endpoint

Each accumulator registered with the `ComputationGraphScheduler` is reachable at:

```
GET /v1/ws/accumulator/{name}
```

The server upgrades the connection to WebSocket after it validates the credential.
Then the server sends each incoming frame to all accumulators with that name. Each graph that declares an accumulator with that name has one.

The server checks **authentication** on the HTTP upgrade request, before the WebSocket handshake completes. There are two ways:

| Method | Example | Notes |
|---|---|---|
| Authorization header | `Authorization: Bearer clk_...` | Your usual API key. Use this for clients that are not browsers. |
| Query parameter | `?token=<ticket>` | A **single-use ticket** from `POST /v1/auth/ws-ticket`. It expires after 60 seconds. It is **not** an API key. The server rejects an API key in the query string. |

Browsers cannot set headers on a WebSocket upgrade request. Thus a browser must use a ticket.
Call `POST /v1/auth/ws-ticket` with your API key. Then open the WebSocket with `?token=<ticket>`.
The scripts in this tutorial are not browser clients, so they use the header.

**Frame format**: the server accepts binary (`0x82`) and text (`0x81`) frames.
The payload is a JSON event. It must have the shape of the boundary type that the graph declares.

---

## Step 1: Confirm the graph is ready

```bash
BASE_URL="http://localhost:8080"
API_KEY="clk_your_api_key_here"

curl -s "${BASE_URL}/v1/health/accumulators" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

The output is similar to this (shortened):

```json
{
  "items": [
    {
      "name": "orderbook",
      "state": "socket_only",
      "reactor": "price_signal_rx"
    }
  ],
  "total": 1
}
```

If the accumulator is not in the list, or its `state` is not `socket_only` or `live`, go back to tutorial 04.

---

## Step 2: Understand the frame layout

`curl` before version 7.86 cannot do WebSocket upgrades. A small Python script with no dependencies can do it.
Before you write the client, learn the wire protocol.

A WebSocket client frame for a JSON payload looks like this:

```
Byte 0: 0x82  (FIN bit set, opcode = 0x2 binary)
Byte 1: 0x80 | <length>  (mask bit set, length if < 126 bytes)
Bytes 2-5: 4-byte masking key (random)
Bytes 6+:   payload XOR'd with the masking key
```

A client **must** mask its frames (RFC 6455 §5.3). The server never masks the frames that it sends to the client.

---

## Step 3: Python one-shot event sender

Save this script as `send_event.py`. It is a small WebSocket client that uses only the Python standard library.
It does not need `websockets`, `aiohttp` or other packages.

```python
#!/usr/bin/env python3
"""Send a single JSON event to a Cloacina accumulator over WebSocket."""

import socket
import struct
import base64
import os
import sys
import json


def send_accumulator_event(host, port, accumulator_name, token, event):
    """Open a WebSocket connection, send one binary frame, and close."""
    path = f"/v1/ws/accumulator/{accumulator_name}"
    ws_key = base64.b64encode(os.urandom(16)).decode()

    sock = socket.create_connection((host, port), timeout=10)

    # HTTP/1.1 upgrade request — API key in the Authorization header
    request = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        f"Authorization: Bearer {token}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {ws_key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n"
        f"\r\n"
    )
    sock.sendall(request.encode())

    # Read until we have the full HTTP response header
    response = b""
    while b"\r\n\r\n" not in response:
        chunk = sock.recv(4096)
        if not chunk:
            raise ConnectionError("Server closed connection during upgrade")
        response += chunk

    status_line = response.split(b"\r\n")[0].decode()
    if "101" not in status_line:
        raise ConnectionError(f"WebSocket upgrade rejected: {status_line}")

    print(f"  WebSocket connected ({status_line.strip()})")

    # Serialize the event to JSON bytes
    payload = json.dumps(event).encode("utf-8")
    mask_key = os.urandom(4)

    # Build the frame header
    frame = bytearray()
    frame.append(0x82)  # FIN + binary opcode

    length = len(payload)
    if length < 126:
        frame.append(0x80 | length)         # mask bit set
    elif length < 65536:
        frame.append(0x80 | 126)
        frame.extend(struct.pack(">H", length))
    else:
        frame.append(0x80 | 127)
        frame.extend(struct.pack(">Q", length))

    frame.extend(mask_key)

    # Mask the payload
    masked = bytearray(length)
    for i in range(length):
        masked[i] = payload[i] ^ mask_key[i % 4]
    frame.extend(masked)

    sock.sendall(frame)
    print(f"  Sent {length} bytes: {json.dumps(event)}")

    # Send a clean close frame (opcode 0x8, masked, no body)
    close_frame = bytearray([0x88, 0x80]) + os.urandom(4)
    sock.sendall(close_frame)

    sock.close()
    print("  Connection closed.")


if __name__ == "__main__":
    host = sys.argv[1] if len(sys.argv) > 1 else "localhost"
    port = int(sys.argv[2]) if len(sys.argv) > 2 else 8080
    token = sys.argv[3] if len(sys.argv) > 3 else os.environ.get("API_KEY", "")

    if not token:
        print("Usage: python3 send_event.py <host> <port> <api-key>", file=sys.stderr)
        sys.exit(1)

    event = {
        "best_bid": 100.10,
        "best_ask": 100.15,
    }

    print(f"Sending event to orderbook accumulator on {host}:{port}...")
    send_accumulator_event(host, port, "orderbook", token, event)
```

Run it:

```bash
python3 send_event.py localhost 8080 "${API_KEY}"
```

Expected output:

```
Sending event to orderbook accumulator on localhost:8080...
  WebSocket connected (HTTP/1.1 101 Switching Protocols)
  Sent 37 bytes: {"best_bid": 100.1, "best_ask": 100.15}
  Connection closed.
```

---

## Step 4: Verify the graph fired

When the event arrives, the `price_signal_rx` reactor evaluates its `when_any` criteria.
`orderbook` is the only declared source, and it has a new value. Thus the reactor fires immediately.

```bash
curl -s "${BASE_URL}/v1/health/graphs/price_signal" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

The response has the live state of the graph and its fire counter (shortened):

```json
{
  "name": "price_signal",
  "health": {
    "state": "running"
  },
  "accumulators": ["orderbook"],
  "paused": false,
  "fires": 1,
  "last_fired_at": "2026-08-01T12:34:56Z"
}
```

The `fires` counter increases on each fire of the graph. If it stays at zero after your event, the graph did not fire.
Then look for deserialization errors in the server log.
To see a record of each fire (inputs, outputs, duration, outcome), list the recent fires:

```bash
curl -s "${BASE_URL}/v1/health/reactors/price_signal_rx/fires" \
  -H "Authorization: Bearer ${API_KEY}" | python3 -m json.tool
```

For the Prometheus metrics of reactors, see the [Metrics Catalog](../../../reference/metrics-catalog/).

:::caution[Type mismatch errors]
The payload must deserialize into the boundary type of your graph (`OrderBook` in tutorial 04).
If the JSON keys are not the same as the struct fields, deserialization fails and the graph does not fire.
Examine the field names: `best_bid` and `best_ask`.
:::

---

## Step 5: Keep one connection open

A new TCP connection for each event costs much time. For a continuous feed of events, keep the WebSocket open and send many frames on the same connection.

```python
#!/usr/bin/env python3
"""Persistent WebSocket producer — sends events at a configurable rate."""

import socket
import struct
import base64
import os
import json
import time
import math


class AccumulatorClient:
    """Persistent WebSocket client for a single accumulator."""

    def __init__(self, host, port, accumulator_name, token, timeout=10):
        path = f"/v1/ws/accumulator/{accumulator_name}"
        ws_key = base64.b64encode(os.urandom(16)).decode()

        self.sock = socket.create_connection((host, port), timeout=timeout)

        request = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            f"Authorization: Bearer {token}\r\n"
            f"Upgrade: websocket\r\n"
            f"Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {ws_key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n"
            f"\r\n"
        )
        self.sock.sendall(request.encode())

        response = b""
        while b"\r\n\r\n" not in response:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("Server closed connection during upgrade")
            response += chunk

        if b"101" not in response.split(b"\r\n")[0]:
            self.sock.close()
            raise ConnectionError("WebSocket upgrade rejected")

    def send(self, event: dict) -> bool:
        """Send a single masked binary frame. Returns True on success."""
        try:
            payload = json.dumps(event).encode("utf-8")
            mask_key = os.urandom(4)

            frame = bytearray()
            frame.append(0x82)  # FIN + binary

            length = len(payload)
            if length < 126:
                frame.append(0x80 | length)
            elif length < 65536:
                frame.append(0x80 | 126)
                frame.extend(struct.pack(">H", length))
            else:
                frame.append(0x80 | 127)
                frame.extend(struct.pack(">Q", length))

            frame.extend(mask_key)
            masked = bytearray(length)
            for i in range(length):
                masked[i] = payload[i] ^ mask_key[i % 4]
            frame.extend(masked)

            self.sock.sendall(frame)
            return True
        except OSError:
            return False

    def close(self):
        try:
            close_frame = bytearray([0x88, 0x80]) + os.urandom(4)
            self.sock.sendall(close_frame)
        except OSError:
            pass
        self.sock.close()


if __name__ == "__main__":
    import sys

    token = sys.argv[1] if len(sys.argv) > 1 else os.environ.get("API_KEY", "")
    events_per_second = 10
    duration_seconds = 30

    client = AccumulatorClient("localhost", 8080, "orderbook", token)
    print(f"Sending {events_per_second} events/sec for {duration_seconds}s...")

    sent = 0
    interval = 1.0 / events_per_second
    start = time.monotonic()
    seq = 0

    while time.monotonic() - start < duration_seconds:
        # Simulate a slowly varying mid-price
        mid = 100.0 + math.sin(seq * 0.05) * 0.5
        spread = 0.05 + abs(math.cos(seq * 0.1)) * 0.10

        event = {
            "best_bid": round(mid - spread / 2, 4),
            "best_ask": round(mid + spread / 2, 4),
        }
        if client.send(event):
            sent += 1
        seq += 1
        time.sleep(interval)

    client.close()
    print(f"Done. Sent {sent} events.")
```

Save the script as `persistent_producer.py`, and run it with your API key:

```bash
python3 persistent_producer.py "${API_KEY}"
```

---

## Step 6: The reactor WebSocket endpoint

Operators can also send commands directly to a reactor through the reactor WebSocket:

```
GET /v1/ws/reactor/{name}
```

The accumulator endpoint accepts any JSON event. The reactor endpoint accepts only JSON `ReactorCommand` messages, in text frames.
A `command` field in snake_case identifies each command.
The reactor answers with `ReactorResponse` JSON. A `type` field identifies each response: `fired`, `state`, `paused`, `resumed` or `error`.

Supported commands:

| Command | Effect |
|---|---|
| `{"command":"force_fire"}` | Fire the graph immediately with the current cache, and ignore the firing criteria |
| `{"command":"fire_with","cache":{...}}` | Fire with the input cache that you give. It replaces the full cache |
| `{"command":"get_state"}` | Return the current input-cache state |
| `{"command":"pause"}` | Stop the reactor from firing |
| `{"command":"resume"}` | Resume a paused reactor |

This example forces a fire from Python:

```python
import socket, base64, os, json

token = os.environ["API_KEY"]

def reactor_command(host, port, reactor_name, token, command):
    path = f"/v1/ws/reactor/{reactor_name}"
    ws_key = base64.b64encode(os.urandom(16)).decode()
    sock = socket.create_connection((host, port), timeout=10)

    request = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        f"Authorization: Bearer {token}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {ws_key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n"
        f"\r\n"
    )
    sock.sendall(request.encode())

    response = b""
    while b"\r\n\r\n" not in response:
        chunk = sock.recv(4096)
        if not chunk:
            break
        response += chunk

    # Send command as a text frame (opcode 0x81)
    payload = json.dumps(command).encode()
    mask_key = os.urandom(4)
    frame = bytearray([0x81, 0x80 | len(payload)])
    frame.extend(mask_key)
    masked = bytearray(b ^ mask_key[i % 4] for i, b in enumerate(payload))
    frame.extend(masked)
    sock.sendall(frame)

    # Read one response frame (simplified — skips frame header parsing)
    resp = sock.recv(4096)
    sock.close()
    # The JSON starts after the 2-byte frame header
    print(json.loads(resp[2:]))

reactor_command("localhost", 8080, "price_signal_rx", token, {"command": "force_fire"})
```

Expected response:

```json
{"type": "fired"}
```

The CLI command `cloacinactl reactor force-fire price_signal_rx` does the same.

---

## Troubleshooting

**HTTP 401 on upgrade**: The credential is missing or not valid. A client that is not a browser sends the API key as `Authorization: Bearer ...`.
A browser client cannot set headers on a WebSocket upgrade. It gets a single-use ticket from `POST /v1/auth/ws-ticket` and sends it as `?token=<ticket>`.
The server rejects an API key in the query string. A ticket expires after 60 seconds, and the server uses it up on the first use.

**HTTP 403 on upgrade**: The key is valid, but it has no permission for this accumulator. A platform admin key has access to all accumulators.
A tenant API key can send only to the accumulators of its tenant.

**Close frame `4404` after the connection**: No registered accumulator has the name in the URL.
Compare the exact name (case-sensitive) with `/v1/health/accumulators`.

**`fires` stays at 0 after you send events**: The payload does not deserialize.
Make sure that the JSON keys are the same as the Rust struct field names that `serde` uses (by default, the snake_case field names).

---

## Next steps

- [**Tutorial 06: Kafka-Sourced Computation Graphs**](../06-kafka-stream/): declare a `stream` accumulator, so that the graph reads events from a Kafka topic without an external producer
