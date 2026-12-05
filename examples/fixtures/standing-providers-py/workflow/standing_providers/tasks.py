"""The provider tasks of the behaviour suite's standing workload
(CLOACINA-T-1394), every five minutes.

One workflow for each tenant. Nine of its tasks are members of six providers;
the Python tasks give each member its parameters and keep what it gave back:

    prepare
      -> pg_write    postgres `execute`: one row for the run in the tenant's table
      -> pg_read     postgres `query`: the number of rows of the run
      -> http_call   http `request`: POST to the receiver
      -> slack_post  slack `post_message`, with `retry_on_429 = true`
      -> fs_write    fs `write_file`: the run's id into a file in `/tmp`
      -> keep
      -> fs_read     fs `read_file`: the file
      -> duck_write  duckdb `query_to_file`: the run's id into a CSV file in `/tmp`
      -> duck_read   duckdb `query`: the CSV file
      -> collect
      -> page        pagerduty `trigger_incident`, `retry_on_429` not set (false)
      -> done

A member prints nothing. What shows that it started is what it did: a row in
the tenant's table (`pg_read` counts them), a call that the receiver kept.
Each call and each row holds the id of the run, `pv.<tenant>.<fire time>`.

The receiver answers an error on purpose on some fire times (see
`.angreal/test/bdd/suite/receiver.py`). On the fire time of minute 55 it
answers 429 to `page`. The PagerDuty member does not retry a 429 unless
`retry_on_429` is set, so that run ends Failed: once an hour, on a schedule
anyone can compute. `collect` runs before `page`, so the context of that run
holds what the other members gave back.

Two agents of a tenant do not share `/tmp`. The write and the read of a run
can go to different agents, and an agent that never ran a write has no file.
So this module makes an empty file at each path when it is imported: a read
on such an agent gives no text, and the task does not fail. The suite's
checker compares the text only when both tasks ran on one agent.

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

WORKFLOW = "standing_providers"
RESULT_KEY = "standing_providers_result"
RUN_KEY = "standing_providers_run"
CONNECTION = "standing"

# The receiver of the suite, in the namespace of the standing deployment.
RECEIVER = "standing-receiver.cloacina-bdd-standing.svc.cluster.local:8091"
POSTGRES = "cloacina-provider-postgres@0.1.0"
HTTP = "cloacina-provider-http@0.1.0"
SLACK = "cloacina-provider-slack@0.1.0"
FS = "cloacina-provider-fs@0.1.1"
DUCKDB = "cloacina-provider-duckdb@0.1.0"
PAGERDUTY = "cloacina-provider-pagerduty@0.1.0"

# The files of the fs and DuckDB members, in the `/tmp` of the agent.
NOTE_PATH = "/tmp/standing-providers-note.txt"
ROWS_PATH = "/tmp/standing-providers-rows.csv"
ROWS_HEADER = "run_id\n"


def seed(path, text):
    """Make the file with `text` when it is absent. A file that is there
    stays: a link fails on it."""
    part = f"{path}.{os.getpid()}.seed"
    try:
        with open(part, "w", encoding="utf-8") as handle:
            handle.write(text)
        try:
            os.link(part, path)
        finally:
            os.remove(part)
    except OSError:
        pass


seed(NOTE_PATH, "")
seed(ROWS_PATH, ROWS_HEADER)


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
    """`pv.<tenant>.<fire time>` for a scheduled run. A run by hand has no
    fire time: `pv.<tenant>.m<milliseconds>`, which the receiver gives no
    planned error."""
    fired = _epoch(scheduled_time)
    if fired is not None:
        return f"pv.{name}.{int(fired)}"
    return f"pv.{name}.m{int((time.time() if now is None else now) * 1000)}"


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
    # postgres: the parameters of the two statements.
    context.set("pg_write_params", [run, name])
    context.set("pg_read_params", [run])
    # http: the path and the body of this run's request.
    context.set("request_path", f"/http/{run}")
    context.set("request_body", {"run": run, "tenant": name})
    # slack: the text of the message.
    context.set("message_text", run)
    # fs: what `write_file` writes.
    context.set("contents", run)
    # duckdb: the parameter of the statement that makes the file.
    context.set("duck_write_params", [run])
    # pagerduty: the incident of this run.
    context.set("incident_dedup_key", run)
    context.set("incident_summary", f"standing providers {run}")
    return context


cloaca.constructor(
    id="pg_write",
    from_=POSTGRES,
    constructor="execute",
    runtime="native",
    config={
        "connection": CONNECTION,
        "sql": "INSERT INTO provider_marks (run_id, tenant) VALUES ($1, $2)",
        "params_key": "pg_write_params",
    },
    dependencies=["prepare"],
)

cloaca.constructor(
    id="pg_read",
    from_=POSTGRES,
    constructor="query",
    runtime="native",
    config={
        "connection": CONNECTION,
        "sql": "SELECT count(*) AS starts FROM provider_marks WHERE run_id = $1",
        "max_rows": 10,
        "params_key": "pg_read_params",
    },
    dependencies=["pg_write"],
)

cloaca.constructor(
    id="http_call",
    from_=HTTP,
    constructor="request",
    config={
        "connection": CONNECTION,
        "method": "POST",
        "url": f"http://{RECEIVER}/http/none",
        "headers": "Content-Type: application/json\nAuthorization: Bearer ${TOKEN}",
        "body": "",
        "accepted_statuses": "",
        "timeout_ms": 10000,
        "output_dir": "",
    },
    grants={"http": [RECEIVER], "env": ["HTTP_STANDING_TOKEN"]},
    dependencies=["pg_read"],
)

cloaca.constructor(
    id="slack_post",
    from_=SLACK,
    constructor="post_message",
    config={
        "connection": CONNECTION,
        "api_url": f"http://{RECEIVER}/slack",
        "channel": "C0STANDING",
        "text": "",
        "timeout_ms": 10000,
        # A 429 of the receiver is retried after its `Retry-After` time.
        "retry_on_429": True,
    },
    grants={"http": [RECEIVER], "env": ["SLACK_STANDING_TOKEN"]},
    dependencies=["http_call"],
)

cloaca.constructor(
    id="fs_write",
    from_=FS,
    constructor="write_file",
    config={"path": NOTE_PATH},
    grants={"fs": ["rw:/tmp"]},
    dependencies=["slack_post"],
)


@cloaca.task(dependencies=["fs_write"])
def keep(context):
    """Keep what the first members gave back, before a later member writes
    the same key (`rows`, `contents`)."""
    _mark(context, "keep")
    rows = context.get("rows", None) or []
    first = rows[0] if rows and isinstance(rows[0], dict) else {}
    context.set(RESULT_KEY, {
        "run": context.get(RUN_KEY, None),
        "postgres_starts": first.get("starts"),
        "http_status": context.get("status", None),
        "http_answer": context.get("json", None),
        "slack_ts": context.get("ts", None),
        "fs_written_bytes": context.get("written_bytes", None),
    })
    # `read_file` writes `contents`: with no text here, a text after it is
    # what the member read.
    context.set("contents", "")
    return context


cloaca.constructor(
    id="fs_read",
    from_=FS,
    constructor="read_file",
    config={"path": NOTE_PATH},
    grants={"fs": ["ro:/tmp"]},
    dependencies=["keep"],
)

cloaca.constructor(
    id="duck_write",
    from_=DUCKDB,
    constructor="query_to_file",
    runtime="native",
    config={
        # A database file is open in one process only; each worker of an
        # agent is a process. So the members use the in-memory database and
        # a file.
        "database": ":memory:",
        "sql": "SELECT CAST(? AS VARCHAR) AS run_id",
        "format": "csv",
        "path": ROWS_PATH,
        "params_key": "duck_write_params",
    },
    dependencies=["fs_read"],
)

cloaca.constructor(
    id="duck_read",
    from_=DUCKDB,
    constructor="query",
    runtime="native",
    config={
        "database": ":memory:",
        "sql": f"SELECT run_id FROM read_csv('{ROWS_PATH}', header = true, "
               "columns = {'run_id': 'VARCHAR'})",
        "max_rows": 10,
    },
    dependencies=["duck_write"],
)


@cloaca.task(dependencies=["duck_read"])
def collect(context):
    _mark(context, "collect")
    result = dict(context.get(RESULT_KEY, None) or {})
    rows = context.get("rows", None) or []
    result["fs_read"] = context.get("contents", None)
    result["duck_read"] = [row.get("run_id") for row in rows if isinstance(row, dict)]
    result["duck_file"] = context.get("file_path", None)
    context.set(RESULT_KEY, result)
    return context


cloaca.constructor(
    id="page",
    from_=PAGERDUTY,
    constructor="trigger_incident",
    config={
        "connection": CONNECTION,
        "events_url": f"http://{RECEIVER}/pagerduty/v2/enqueue",
        "summary": "standing providers",
        "source": "standing-providers",
        "severity": "info",
        "dedup_key": "",
        "timeout_ms": 10000,
    },
    grants={"http": [RECEIVER], "env": ["PAGERDUTY_STANDING_ROUTING_KEY"]},
    dependencies=["collect"],
)


@cloaca.task(dependencies=["page"])
def done(context):
    _mark(context, "done")
    result = dict(context.get(RESULT_KEY, None) or {})
    result["paged"] = context.get("dedup_key", None)
    context.set(RESULT_KEY, result)
    return context


# Every fifth minute.
@cloaca.trigger(on="standing_providers", cron="*/5 * * * *")
def standing_providers_schedule():
    pass
