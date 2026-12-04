"""The Python consumer of cloacina-provider-athena (CLOACINA-T-1340).

    count_orders (run_query, query in the config) -> pick_query (Python)
      -> run_picked (run_query, query from the context) -> report (Python)
    rows_ready (query_returns_rows) runs this workflow when its query
    returns a row; no_rows never fires.

The results go to `s3://<ATHENA_CONSUMER_BUCKET>/athena/`, so a test can
point the package at its own bucket. The credentials, the region and the
endpoint come from the AWS SDK's default chain (for example
`AWS_ENDPOINT_URL`).
"""
from __future__ import annotations

import os

import cloaca

BUCKET = os.environ.get("ATHENA_CONSUMER_BUCKET", "athena-consumer")
FROM = "cloacina-provider-athena@0.1.0"
WHERE = {
    "region": "",
    "endpoint": "",
    "workgroup": "",
    "database": "",
    "output_location": f"s3://{BUCKET}/athena/",
    "timeout_secs": 120,
}

cloaca.constructor(
    id="count_orders",
    from_=FROM,
    constructor="run_query",
    runtime="native",
    config={**WHERE, "query": "SELECT 3 AS orders"},
)


@cloaca.task(dependencies=["count_orders"])
def pick_query(context):
    context.set("first_result", context.get("result_location"))
    context.set("query_text", "SELECT 'late' AS status")
    return context


cloaca.constructor(
    id="run_picked",
    from_=FROM,
    constructor="run_query",
    runtime="native",
    config={**WHERE, "query": ""},
    dependencies=["pick_query"],
)


@cloaca.task(dependencies=["run_picked"])
def report(context):
    context.set(
        "results",
        [context.get("first_result"), context.get("result_location")],
    )
    return context


@cloaca.trigger(
    name="rows_ready",
    on="athena_consumer",
    poll_interval="5m",
    from_=FROM,
    constructor="query_returns_rows",
    runtime="native",
    config={**WHERE, "query": "SELECT 1 AS ready"},
)
def rows_ready():
    """Not called: the provider member polls."""


@cloaca.trigger(
    name="no_rows",
    on="athena_consumer",
    poll_interval="5m",
    from_=FROM,
    constructor="query_returns_rows",
    runtime="native",
    config={**WHERE, "query": "SELECT 1 AS ready WHERE 1 = 0"},
)
def no_rows():
    """Not called: the provider member polls."""
