"""Workflow secrets e2e fixture (CLOACINA-T-1520).

The task reads the field `password` of the workflow secret `orders-db` and
stores its SHA-256 in the context, never the value. With `hold_seconds` in
the run's context, the task then waits that long, so the lane can read the
environment and the arguments of the worker process.
"""
from __future__ import annotations

import hashlib
import time

import cloaca


@cloaca.workflow_secrets("orders-db")
@cloaca.task(id="read_secret", dependencies=[])
def read_secret(context):
    value = context.secret_field("orders-db", "password")
    context.set("orders_db_sha256", hashlib.sha256(value.encode()).hexdigest())
    hold = int(context.get("hold_seconds") or 0)
    if hold > 0:
        time.sleep(hold)
    return context
