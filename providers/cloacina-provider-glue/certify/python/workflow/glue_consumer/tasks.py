"""The Python consumer of cloacina-provider-glue (CLOACINA-T-1341).

    make_db (create_database) -> make_table (create_table)
      -> read_schema (get_table_schema) -> add_column (Python)
      -> widen (update_table_schema, columns from the context)
      -> pick_days (Python) -> add_days (add_partitions, from the context)
      -> list_days (list_partitions) -> report (Python)
    table_changed (schema_changed) runs this workflow when the table gets a
    version with another schema.

The database is `GLUE_CONSUMER_DATABASE` (default `glue_consumer`), so a
test can point the package at its own. The credentials, the region and the
endpoint come from the AWS SDK's default chain (for example
`AWS_ENDPOINT_URL`).
"""
from __future__ import annotations

import os

import cloaca

DATABASE = os.environ.get("GLUE_CONSUMER_DATABASE", "glue_consumer")
FROM = "cloacina-provider-glue@0.1.0"
WHERE = {"region": "", "endpoint": "", "catalog_id": ""}
TABLE = {**WHERE, "database": DATABASE, "table": "events"}

cloaca.constructor(
    id="make_db",
    from_=FROM,
    constructor="create_database",
    runtime="native",
    config={
        **WHERE,
        "database": DATABASE,
        "description": "Python consumer",
        "location_uri": "",
    },
)

cloaca.constructor(
    id="make_table",
    from_=FROM,
    constructor="create_table",
    runtime="native",
    config={
        **TABLE,
        "columns": '[{"name": "id", "type": "bigint"}]',
        "partition_keys": '[{"name": "day", "type": "string"}]',
        "location": "s3://glue-consumer/events/",
        "format": "json",
        "description": "",
    },
    dependencies=["make_db"],
)

cloaca.constructor(
    id="read_schema",
    from_=FROM,
    constructor="get_table_schema",
    runtime="native",
    config=TABLE,
    dependencies=["make_table"],
)


@cloaca.task(dependencies=["read_schema"])
def add_column(context):
    context.set("first_version", context.get("version_id"))
    columns = list(context.get("columns"))
    columns.append({"name": "kind", "type": "string", "comment": "added in Python"})
    context.set("new_columns", columns)
    return context


cloaca.constructor(
    id="widen",
    from_=FROM,
    constructor="update_table_schema",
    runtime="native",
    config={**TABLE, "columns": ""},
    dependencies=["add_column"],
)


@cloaca.task(dependencies=["widen"])
def pick_days(context):
    context.set("partition_values", [["2026-12-01"], ["2026-12-02"]])
    return context


cloaca.constructor(
    id="add_days",
    from_=FROM,
    constructor="add_partitions",
    runtime="native",
    config={**TABLE, "partitions": ""},
    dependencies=["pick_days"],
)

cloaca.constructor(
    id="list_days",
    from_=FROM,
    constructor="list_partitions",
    runtime="native",
    config={**TABLE, "expression": "", "max_partitions": 100},
    dependencies=["add_days"],
)


@cloaca.task(dependencies=["list_days"])
def report(context):
    context.set(
        "report",
        {
            "versions": [context.get("first_version"), context.get("version_id")],
            "columns": [c["name"] for c in context.get("columns")],
            "days": sorted(p["values"][0] for p in context.get("partitions")),
        },
    )
    return context


@cloaca.trigger(
    name="table_changed",
    on="glue_consumer",
    poll_interval="5m",
    from_=FROM,
    constructor="schema_changed",
    runtime="native",
    config=TABLE,
)
def table_changed():
    """Not called: the provider member polls."""
