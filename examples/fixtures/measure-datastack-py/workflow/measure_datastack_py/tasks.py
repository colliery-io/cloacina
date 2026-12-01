"""Measurement fixture (CLOACINA-T-1132).

One task that imports pandas, pyarrow and duckdb, the dependencies the
compiler vendored from requirements.lock, and uses each once: a frame, a
table made from it, and a query over the table.
"""
from __future__ import annotations

import cloaca


@cloaca.task(dependencies=[])
def summarize(context):
    import duckdb
    import pandas as pd
    import pyarrow as pa

    frame = pd.DataFrame({"key": ["a", "b", "a", "c"], "value": [1, 2, 3, 4]})
    arrow_table = pa.Table.from_pandas(frame)
    rows = duckdb.sql(
        "SELECT key, sum(value) AS total FROM arrow_table GROUP BY key ORDER BY key"
    ).fetchall()
    context.set("measure_rows", len(rows))
    context.set("measure_total_a", int(rows[0][1]))
    context.set("measure_arrow_rows", arrow_table.num_rows)
    return context
