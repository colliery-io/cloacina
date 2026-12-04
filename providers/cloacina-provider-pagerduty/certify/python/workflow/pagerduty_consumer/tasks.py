"""The Python consumer of cloacina-provider-pagerduty (CLOACINA-T-1337).

    page (trigger_incident) -> carry_key (Python task) -> resolve (resolve_incident)

The events API address comes from `PAGERDUTY_CONSUMER_ADDR` (host:port), so
a test can point the package at its local test server. The routing key comes
from the credential `PAGERDUTY_CONSUMER_ROUTING_KEY`.
"""
from __future__ import annotations

import os

import cloaca

ADDR = os.environ.get("PAGERDUTY_CONSUMER_ADDR", "127.0.0.1:18737")
EVENTS_URL = f"http://{ADDR}/v2/enqueue"
GRANTS = {"http": [ADDR], "env": ["PAGERDUTY_CONSUMER_ROUTING_KEY"]}

cloaca.constructor(
    id="page",
    from_="cloacina-provider-pagerduty@0.1.0",
    constructor="trigger_incident",
    config={
        "connection": "consumer",
        "events_url": EVENTS_URL,
        "summary": "Nightly load failed",
        "source": "etl-runner",
        "severity": "error",
        "dedup_key": "",
        "timeout_ms": 5000,
        "retry_on_429": False,
    },
    grants=GRANTS,
)


@cloaca.task(dependencies=["page"])
def carry_key(context):
    context.set("incident_dedup_key", context.get("dedup_key"))
    return context


cloaca.constructor(
    id="resolve",
    from_="cloacina-provider-pagerduty@0.1.0",
    constructor="resolve_incident",
    config={
        "connection": "consumer",
        "events_url": EVENTS_URL,
        "dedup_key": "",
        "timeout_ms": 5000,
        "retry_on_429": False,
    },
    grants=GRANTS,
    dependencies=["carry_key"],
)
