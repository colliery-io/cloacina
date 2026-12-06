"""The MySQL tasks of the behaviour suite's standing workload
(CLOACINA-T-1395), every five minutes.

One workflow for each tenant. Two of its tasks are members of
`cloacina-provider-mysql`; the Python tasks give each member its parameters
and keep what it gave back:

    prepare
      -> my_write   mysql `execute`: calls the procedure `provider_mark`,
                    which writes one row for the run in the tenant's table
      -> my_read    mysql `query`: the number of rows of the run
      -> collect

A member prints nothing. What shows that `my_write` started is its row: the
procedure writes one row for each call, and `my_read` counts them. Each row
holds the id of the run, `my.<tenant>.<fire time>`.

The procedure answers an error on purpose on some fire times (see
`.angreal/test/bdd/suite/mysql_pod.py`): on minutes 20 and 50 the first call
of the run gets MySQL's deadlock error, after its row is written. The
provider does not retry. The attempt fails, the retry policy of the task
starts it again, and the second call gets no error: that run has two rows.

The names below are also in the suite's description of the workload
(`.angreal/test/bdd/suite/workload.py`); a unit test compares them.
"""
from __future__ import annotations

import json
import os
import socket
import time
from datetime import datetime

import cloaca

WORKFLOW = "standing_mysql"
RESULT_KEY = "standing_mysql_result"
RUN_KEY = "standing_mysql_run"
CONNECTION = "standing"
MYSQL = "cloacina-provider-mysql@0.1.0"


def tenant():
    """The tenant of the agent, from the environment the bring-up gives it."""
    return os.environ.get("CLOACINA_VAR_STANDING_TENANT", "") or "unknown"


def _epoch(stamp):
    if not stamp or not isinstance(stamp, str):
        return None
    try:
        # Before Python 3.11, `fromisoformat` does not read a trailing Z.
        return datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp()  # noqa: FURB162
    except ValueError:
        return None


def run_id(name, scheduled_time, now=None):
    """`my.<tenant>.<fire time>` for a scheduled run. A run by hand has no
    fire time: `my.<tenant>.m<milliseconds>`, which the procedure gives no
    planned error."""
    fired = _epoch(scheduled_time)
    if fired is not None:
        return f"my.{name}.{int(fired)}"
    return f"my.{name}.m{int((time.time() if now is None else now) * 1000)}"


def _mark(context, task):
    """One marked line for each start of a Python task body."""
    line = "STANDING_MARK " + json.dumps({
        "workflow": WORKFLOW, "task": task, "scheduled_time": context.get("scheduled_time", None),
        "schedule_id": context.get("schedule_id", None),
        "run_once_tag": context.get("run_once_tag", None),
        "host": socket.gethostname(), "pid": os.getpid(), "at": time.time()}, sort_keys=True)
    print(line, flush=True)


@cloaca.task(dependencies=[])
def prepare(context):
    _mark(context, "prepare")
    name = tenant()
    run = run_id(name, context.get("scheduled_time", None))
    context.set(RUN_KEY, run)
    context.set("my_write_params", [run, name])
    context.set("my_read_params", [run])
    return context


cloaca.constructor(
    id="my_write",
    from_=MYSQL,
    constructor="execute",
    runtime="native",
    config={
        "connection": CONNECTION,
        "sql": "CALL provider_mark(?, ?)",
        "params_key": "my_write_params",
    },
    dependencies=["prepare"],
)

cloaca.constructor(
    id="my_read",
    from_=MYSQL,
    constructor="query",
    runtime="native",
    config={
        "connection": CONNECTION,
        "sql": "SELECT count(*) AS starts, "
               "CAST(COALESCE(SUM(fault IS NOT NULL), 0) AS SIGNED) AS faults "
               "FROM provider_marks WHERE run_id = ?",
        "max_rows": 10,
        "params_key": "my_read_params",
    },
    dependencies=["my_write"],
)


@cloaca.task(dependencies=["my_read"])
def collect(context):
    _mark(context, "collect")
    rows = context.get("rows", None) or []
    first = rows[0] if rows and isinstance(rows[0], dict) else {}
    context.set(RESULT_KEY, {
        "run": context.get(RUN_KEY, None),
        "mysql_starts": first.get("starts"),
        "mysql_faults": first.get("faults"),
    })
    return context


# Every fifth minute.
@cloaca.trigger(on="standing_mysql", cron="*/5 * * * *")
def standing_mysql_schedule():
    pass
