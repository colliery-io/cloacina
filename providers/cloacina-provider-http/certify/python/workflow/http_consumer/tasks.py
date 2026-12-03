"""The Python consumer of cloacina-provider-http (CLOACINA-T-1335).

    post_event (request member) -> read_answer (Python task)
    service_ready (url_matches member) runs this workflow when /ready answers 200

The server address comes from `HTTP_CONSUMER_ADDR` (host:port), so a test
can point the package at its local test server. The `Authorization` header
comes from the credential `HTTP_CONSUMER_TOKEN`.
"""
from __future__ import annotations

import os

import cloaca

ADDR = os.environ.get("HTTP_CONSUMER_ADDR", "127.0.0.1:18735")

cloaca.constructor(
    id="post_event",
    from_="cloacina-provider-http@0.1.0",
    constructor="request",
    config={
        "connection": "consumer",
        "method": "POST",
        "url": f"http://{ADDR}/events",
        "headers": "Content-Type: application/json\nAuthorization: Bearer ${TOKEN}",
        "body": '{"event": "deploy"}',
        "accepted_statuses": "",
        "timeout_ms": 5000,
        "output_dir": "",
        "retry_on_429": False,
    },
    grants={"http": [ADDR], "env": ["HTTP_CONSUMER_TOKEN"]},
)


@cloaca.task(dependencies=["post_event"])
def read_answer(context):
    answer = context.get("json") or {}
    context.set("event_id", answer.get("id"))
    return context


@cloaca.trigger(
    name="service_ready",
    on="http_consumer",
    poll_interval="1s",
    from_="cloacina-provider-http@0.1.0",
    constructor="url_matches",
    config={
        "connection": "consumer",
        "method": "GET",
        "url": f"http://{ADDR}/ready",
        "headers": "",
        "body": "",
        "timeout_ms": 2000,
        "status": 200,
        "json_pointer": "",
        "json_value": "",
        "once": True,
    },
    grants={"http": [ADDR]},
)
def service_ready():
    """Not called: the provider member polls."""
