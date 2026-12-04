"""The Python consumer of cloacina-provider-slack (CLOACINA-T-1336).

    build_message (Python task) -> post_alert (post_message member)

The API address comes from `SLACK_CONSUMER_ADDR` (host:port), so a test can
point the package at its local test server. The bot token comes from the
credential `SLACK_CONSUMER_TOKEN`.
"""
from __future__ import annotations

import os

import cloaca

ADDR = os.environ.get("SLACK_CONSUMER_ADDR", "127.0.0.1:18736")


@cloaca.task(dependencies=[])
def build_message(context):
    failed = context.get("failed_jobs") or 0
    context.set("message_text", f"{failed} jobs failed")
    context.set(
        "message_blocks",
        [{"type": "section", "text": {"type": "mrkdwn", "text": f"*{failed}* jobs failed"}}],
    )
    return context


cloaca.constructor(
    id="post_alert",
    from_="cloacina-provider-slack@0.1.0",
    constructor="post_message",
    config={
        "connection": "consumer",
        "api_url": f"http://{ADDR}/api",
        "channel": "C0CONSUMER1",
        "text": "",
        "timeout_ms": 5000,
        "retry_on_429": False,
    },
    grants={"http": [ADDR], "env": ["SLACK_CONSUMER_TOKEN"]},
    dependencies=["build_message"],
)
