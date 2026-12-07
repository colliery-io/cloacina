"""The AWS tasks of the behaviour suite's standing workload
(CLOACINA-T-1396), every five minutes.

One workflow for each tenant. Twelve of its tasks are members of four
providers (s3, glue, athena, iceberg); the Python tasks give each member its
parameters and keep what it gave back:

    prepare
      -> s3_put        s3 `put_object`: one CSV row with the run's id
      -> s3_list       s3 `list`: the keys of the run
      -> glue_db       glue `create_database`: the tenant's database
      -> glue_table    glue `create_table`: the table `marks` over the folder
                       of the object
      -> lake_table    athena `run_query`: make the Iceberg table `lake` if it
                       is not there
      -> keep
      -> athena_query  athena `run_query`: select the row of the run from
                       `marks`
      -> s3_get        s3 `get_object`: the result file of the query
      -> lake_before   iceberg `list_snapshots`: the snapshots of `lake`
      -> mark
      -> lake_append   athena `run_query`: insert the run's row into `lake`
      -> lake_after    iceberg `list_snapshots`: the snapshots after it
      -> collect
      -> lake_trim     athena `run_query`: drop `lake` when it has many
                       snapshots, else `SELECT 1`
      -> scratch_list  s3 `list`: the scratch folder
      -> sweep
      -> s3_delete     s3 `delete`: the run's objects, and old ones
      -> done

The iceberg provider reads only. The snapshot that `lake_after` reads is
committed by the Athena insert of `lake_append`.

The members call the AWS Emulator of the suite. It keeps everything in
memory, so a new emulator is empty. Each run makes what it needs when it is
not there: the database and the two tables. The bucket is made by the
emulator's pod (`.angreal/test/bdd/suite/aws_emulator.py`): the s3 provider
has no member that makes a bucket.

A tenant has its own bucket (`standing-<tenant>`) and its own Glue database
(`standing_<tenant>`). The module reads the tenant, and the endpoint of the
emulator, from the environment of the agent when it is imported. A member
with an endpoint in its config calls S3 in path style, which the emulator
needs.

A member prints nothing. What shows that it ran is what the next member
reads back: the key that `s3_list` finds, the row that the query finds, the
snapshot that `lake_after` finds. Each holds the id of the run,
`aw.<tenant>.<fire time>`.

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

WORKFLOW = "standing_aws"
RESULT_KEY = "standing_aws_result"
RUN_KEY = "standing_aws_run"

S3 = "cloacina-provider-s3@0.1.0"
GLUE = "cloacina-provider-glue@0.1.0"
ATHENA = "cloacina-provider-athena@0.1.0"
ICEBERG = "cloacina-provider-iceberg@0.2.0"


def tenant():
    """The tenant of the agent, from the environment the bring-up gives it."""
    return os.environ.get("CLOACINA_VAR_STANDING_TENANT", "") or "unknown"


TENANT = tenant()
# A bucket name allows no underscore; a database name allows no hyphen.
BUCKET = "standing-" + TENANT.replace("_", "-")
DATABASE = "standing_" + TENANT
# Set in the config of each member, so S3 is called in path style.
ENDPOINT = os.environ.get("AWS_ENDPOINT_URL", "")

# Everything a run writes with S3 is under this folder; the Iceberg table has
# its own.
SCRATCH = "scratch/"
MARKS = "marks/"
MARKS_TABLE = "marks"
MARKS_COLUMNS = [{"name": "run", "type": "string"}, {"name": "slot", "type": "bigint"}]
LAKE_TABLE = "lake"
# `lake_trim` drops the Iceberg table when it has this many snapshots: each
# commit writes a metadata file that lists every snapshot.
LAKE_MAX_SNAPSHOTS = 48
# The result folder of each Athena task. Nothing reads the results of the
# tasks in WIPED, so `sweep` deletes all of them.
RESULTS = {"athena_query": "athena/select/", "lake_table": "athena/table/",
           "lake_append": "athena/append/", "lake_trim": "athena/trim/"}
WIPED = ("lake_table", "lake_append", "lake_trim")
# `sweep` deletes the data object of a run that is this much older, in
# seconds: a run that failed did not delete its own.
OLD_SECONDS = 3600
QUERY_TIMEOUT_SECONDS = 120

WHERE = {"region": "", "endpoint": ENDPOINT}
S3_AT = {**WHERE, "bucket": BUCKET}
GLUE_AT = {**WHERE, "catalog_id": "", "database": DATABASE}
ICEBERG_AT = {**WHERE, "catalog_id": "", "warehouse": "", "database": DATABASE,
              "table": LAKE_TABLE, "max_snapshots": 1000}


def athena_at(task, query):
    return {**WHERE, "workgroup": "", "database": DATABASE,
            "output_location": f"s3://{BUCKET}/{SCRATCH}{RESULTS[task]}",
            "query": query, "timeout_secs": QUERY_TIMEOUT_SECONDS}


def _epoch(stamp):
    if not stamp or not isinstance(stamp, str):
        return None
    try:
        # Before Python 3.11, `fromisoformat` does not read a trailing Z.
        return datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp()  # noqa: FURB162
    except ValueError:
        return None


def run_id(name, scheduled_time, now=None):
    """(`aw.<tenant>.<fire time>`, the fire time) for a scheduled run. A run
    by hand has no fire time: `aw.<tenant>.m<milliseconds>`, with the
    milliseconds as its number."""
    fired = _epoch(scheduled_time)
    if fired is not None:
        return f"aw.{name}.{int(fired)}", int(fired)
    stamp = int((time.time() if now is None else now) * 1000)
    return f"aw.{name}.m{stamp}", stamp


def fire_time(run):
    """The fire time in a run's id, or None for a run by hand."""
    last = str(run).rsplit(".", 1)[-1]
    return int(last) if last.isdigit() else None


def marks_key(run):
    return f"{run}.csv"


def select_sql(run):
    return f"SELECT run, slot FROM {MARKS_TABLE} WHERE run = '{run}'"


def insert_sql(run, slot):
    return f"INSERT INTO {LAKE_TABLE} VALUES ('{run}', {int(slot)})"


def csv_rows(text):
    """The data rows of a result file of Athena: a header row, then each
    field in double quotes."""
    lines = [line for line in str(text or "").splitlines() if line.strip()]
    return [[field.strip().strip('"') for field in line.split(",")] for line in lines[1:]]


def swept(keys, run, own_result):
    """The keys under the scratch folder that `sweep` deletes: the data
    object and the query result of this run, the result of each Athena task
    that nothing reads, and the data object of a run that is an hour older."""
    fired = fire_time(run)
    wiped = tuple(RESULTS[task] for task in WIPED)
    found = {MARKS + marks_key(run)}
    if own_result:
        found.update((own_result, f"{own_result}.metadata"))
    for key in keys or []:
        if not isinstance(key, str):
            continue
        if key.startswith(wiped):
            found.add(key)
        elif key.startswith(MARKS) and fired is not None:
            other = fire_time(key[len(MARKS):].rsplit(".csv", 1)[0])
            if other is not None and other < fired - OLD_SECONDS:
                found.add(key)
    return sorted(found)


def _mark(context, task):
    """One marked line for each start of a Python task body."""
    line = "STANDING_MARK " + json.dumps({
        "workflow": WORKFLOW, "task": task, "scheduled_time": context.get("scheduled_time", None),
        "schedule_id": context.get("schedule_id", None),
        "run_once_tag": context.get("run_once_tag", None),
        "host": socket.gethostname(), "pid": os.getpid(), "at": time.time()}, sort_keys=True)
    print(line, flush=True)


def _keep(context, **values):
    result = dict(context.get(RESULT_KEY, None) or {})
    result.update(values)
    context.set(RESULT_KEY, result)


@cloaca.task(dependencies=[])
def prepare(context):
    _mark(context, "prepare")
    run, slot = run_id(TENANT, context.get("scheduled_time", None))
    context.set(RUN_KEY, run)
    context.set("standing_aws_slot", slot)
    # s3 `put_object`: the key and the body of this run's object.
    context.set("object_key", marks_key(run))
    context.set("body", f"{run},{slot}\n")
    # s3 `list`: the keys that start with the run's id.
    context.set("list_prefix", run)
    _keep(context, run=run, bucket=BUCKET, database=DATABASE)
    return context


cloaca.constructor(
    id="s3_put",
    from_=S3,
    constructor="put_object",
    runtime="native",
    config={**S3_AT, "prefix": SCRATCH + MARKS, "key": "", "content_type": "text/csv"},
    dependencies=["prepare"],
)

cloaca.constructor(
    id="s3_list",
    from_=S3,
    constructor="list",
    runtime="native",
    config={**S3_AT, "prefix": SCRATCH + MARKS, "max_keys": 10},
    dependencies=["s3_put"],
)

cloaca.constructor(
    id="glue_db",
    from_=GLUE,
    constructor="create_database",
    runtime="native",
    config={**GLUE_AT, "description": "standing workload", "location_uri": ""},
    dependencies=["s3_list"],
)

cloaca.constructor(
    id="glue_table",
    from_=GLUE,
    constructor="create_table",
    runtime="native",
    config={
        **GLUE_AT,
        "table": MARKS_TABLE,
        "columns": json.dumps(MARKS_COLUMNS),
        "partition_keys": "",
        "location": f"s3://{BUCKET}/{SCRATCH}{MARKS}",
        "format": "csv",
        "description": "",
    },
    dependencies=["glue_db"],
)

cloaca.constructor(
    id="lake_table",
    from_=ATHENA,
    constructor="run_query",
    runtime="native",
    config=athena_at(
        "lake_table",
        f"CREATE TABLE IF NOT EXISTS {LAKE_TABLE} (run string, slot bigint) "
        f"LOCATION 's3://{BUCKET}/lake/' TBLPROPERTIES ('table_type' = 'ICEBERG')"),
    dependencies=["glue_table"],
)


@cloaca.task(dependencies=["lake_table"])
def keep(context):
    """Keep what the s3 and glue members gave back, before a later member
    writes the same key, and give `athena_query` its statement."""
    _mark(context, "keep")
    run = context.get(RUN_KEY, None)
    _keep(context,
          s3_keys=context.get("keys", None),
          s3_size=context.get("size", None),
          glue_table=context.get("table", None),
          glue_location=context.get("location", None),
          glue_format=context.get("format", None),
          glue_columns=[column.get("name") for column in context.get("columns", None) or []
                        if isinstance(column, dict)],
          glue_version=context.get("version_id", None))
    context.set("query_text", select_sql(run))
    # `get_object` writes `body`: with no text here, a text after it is what
    # the member read.
    context.set("body", "")
    return context


cloaca.constructor(
    id="athena_query",
    from_=ATHENA,
    constructor="run_query",
    runtime="native",
    config=athena_at("athena_query", ""),
    dependencies=["keep"],
)

# `run_query` puts the key of its result file in `object_key`.
cloaca.constructor(
    id="s3_get",
    from_=S3,
    constructor="get_object",
    runtime="native",
    config={**S3_AT, "prefix": "", "key": "", "output_dir": ""},
    dependencies=["athena_query"],
)

cloaca.constructor(
    id="lake_before",
    from_=ICEBERG,
    constructor="list_snapshots",
    runtime="native",
    config=ICEBERG_AT,
    dependencies=["s3_get"],
)


@cloaca.task(dependencies=["lake_before"])
def mark(context):
    """Keep the rows of the query and the number of snapshots before the
    insert, and give `lake_append` its statement."""
    _mark(context, "mark")
    run = context.get(RUN_KEY, None)
    _keep(context,
          athena_state=context.get("state", None),
          athena_result=context.get("object_key", None),
          athena_rows=csv_rows(context.get("body", None)),
          lake_before=context.get("snapshot_count", None))
    # The list of the snapshots is not kept in the run's context.
    context.set("snapshots", [])
    context.set("snapshot_count", None)
    context.set("query_text", insert_sql(run, context.get("standing_aws_slot", None) or 0))
    return context


cloaca.constructor(
    id="lake_append",
    from_=ATHENA,
    constructor="run_query",
    runtime="native",
    config=athena_at("lake_append", ""),
    dependencies=["mark"],
)

cloaca.constructor(
    id="lake_after",
    from_=ICEBERG,
    constructor="list_snapshots",
    runtime="native",
    config=ICEBERG_AT,
    dependencies=["lake_append"],
)


@cloaca.task(dependencies=["lake_after"])
def collect(context):
    """Keep the number of snapshots after the insert and what the last one
    says, and give `lake_trim` and `scratch_list` their parameters."""
    _mark(context, "collect")
    snapshots = [item for item in context.get("snapshots", None) or [] if isinstance(item, dict)]
    last = snapshots[-1] if snapshots else {}
    summary = last.get("summary") if isinstance(last.get("summary"), dict) else {}
    count = context.get("snapshot_count", None)
    _keep(context,
          lake_after=count,
          lake_operation=last.get("operation"),
          lake_added_records=summary.get("added-records"))
    context.set("snapshots", [])
    full = isinstance(count, int) and count >= LAKE_MAX_SNAPSHOTS
    context.set("query_text", f"DROP TABLE IF EXISTS {LAKE_TABLE}" if full else "SELECT 1")
    # `scratch_list` lists the whole scratch folder.
    context.set("list_prefix", "")
    return context


cloaca.constructor(
    id="lake_trim",
    from_=ATHENA,
    constructor="run_query",
    runtime="native",
    config=athena_at("lake_trim", ""),
    dependencies=["collect"],
)

cloaca.constructor(
    id="scratch_list",
    from_=S3,
    constructor="list",
    runtime="native",
    config={**S3_AT, "prefix": SCRATCH, "max_keys": 5000},
    dependencies=["lake_trim"],
)


@cloaca.task(dependencies=["scratch_list"])
def sweep(context):
    """Give `s3_delete` the keys to delete."""
    _mark(context, "sweep")
    result = context.get(RESULT_KEY, None) or {}
    own = str(result.get("athena_result") or "")
    own = own[len(SCRATCH):] if own.startswith(SCRATCH) else ""
    keys = swept(context.get("keys", None), context.get(RUN_KEY, None), own)
    context.set("object_keys", keys)
    context.set("keys", [])
    return context


cloaca.constructor(
    id="s3_delete",
    from_=S3,
    constructor="delete",
    runtime="native",
    config={**S3_AT, "prefix": SCRATCH, "key": ""},
    dependencies=["sweep"],
)


@cloaca.task(dependencies=["s3_delete"])
def done(context):
    _mark(context, "done")
    _keep(context, deleted=context.get("deleted_count", None))
    context.set("deleted", [])
    context.set("object_keys", [])
    return context


# Every fifth minute.
@cloaca.trigger(on="standing_aws", cron="*/5 * * * *")
def standing_aws_schedule():
    pass
