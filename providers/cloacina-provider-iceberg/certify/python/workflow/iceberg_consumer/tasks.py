"""The Python consumer of cloacina-provider-iceberg (CLOACINA-T-1342).

    snapshots (list_snapshots) -> report (Python)
    table_committed (new_snapshot) runs this workflow when the table gets a
    new snapshot.

The table is `orders` in the Glue database `ICEBERG_CONSUMER_DATABASE`
(default `iceberg_consumer`), so a test can point the package at its own.
The credentials, the region and the endpoint come from the AWS SDK's
default chain (for example `AWS_ENDPOINT_URL`).
"""
from __future__ import annotations

import os

import cloaca

DATABASE = os.environ.get("ICEBERG_CONSUMER_DATABASE", "iceberg_consumer")
FROM = "cloacina-provider-iceberg@0.1.0"
TABLE = {
    "region": "",
    "endpoint": "",
    "catalog_id": "",
    "warehouse": "",
    "database": DATABASE,
    "table": "orders",
}

cloaca.constructor(
    id="snapshots",
    from_=FROM,
    constructor="list_snapshots",
    runtime="native",
    config={**TABLE, "max_snapshots": 100},
)


@cloaca.task(dependencies=["snapshots"])
def report(context):
    snapshots = context.get("snapshots")
    context.set(
        "report",
        {
            "count": context.get("snapshot_count"),
            "current": context.get("current_snapshot_id"),
            "records": [int(s["summary"]["added-records"]) for s in snapshots],
            "sequence": [s["sequence_number"] for s in snapshots],
        },
    )
    return context


@cloaca.trigger(
    name="table_committed",
    on="iceberg_consumer",
    poll_interval="5m",
    from_=FROM,
    constructor="new_snapshot",
    runtime="native",
    config=TABLE,
)
def table_committed():
    """Not called: the provider member polls."""
