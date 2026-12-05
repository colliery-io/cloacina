"""Rules of the AWS provider tasks, in the Providers row (CLOACINA-T-1396).

Each tenant runs `standing_aws` every five minutes: a workflow whose tasks
are members of the s3, glue, athena and iceberg providers, on the AWS
Emulator of the suite (`aws_emulator.py`). A member prints no mark, and the
emulator keeps no list of its calls. So these rules read the server's rows
of each task, and what the members of a run read back from the emulator,
which the run keeps in its context:

- the keys that s3 `list` found under the id of the run, after `put_object`;
- the table that glue `create_table` gave back;
- the rows that the Athena query found, read from its result file with s3
  `get_object`;
- the number of snapshots of the Iceberg table before and after the Athena
  insert of the run, read with iceberg `list_snapshots`.

The emulator keeps its state in memory. A run makes its database and its
tables when they are not there, so a run after a new start of the emulator
is judged as each other run.

The scenario of `features/providers_aws/` shows each promise once. These
rules judge every run, for every tenant.
"""

from __future__ import annotations

from .. import aws_emulator, workload
from ..engine import broken, holds, unknown
from . import _shared, providers

CHAPTER = "providers_aws"

# Each task of the workflow's runs of the last 170 minutes, with what names
# the run and what its AWS tasks gave back. The columns are those of the
# query of `providers.py`, so `providers.Run` reads the rows.
TASKS_SQL = (
    "SELECT te.id AS task_id, we.id AS run_id, we.status AS run_status, "
    "we.started_at AS run_started_at, we.completed_at AS run_completed_at, "
    "te.task_name, te.status, te.attempt, te.fleet_agent_id, te.started_at, te.completed_at, "
    "left(coalesce(te.last_error, te.error_details, ''), 300) AS error, "
    "c.value::jsonb ->> 'scheduled_time' AS scheduled_time, "
    f"c.value::jsonb ->> '{workload.AWS_RUN_KEY}' AS provider_run, "
    f"c.value::jsonb -> '{workload.AWS_RESULT_KEY}' AS result "
    "FROM {schema}.task_executions te "
    "JOIN {schema}.workflow_executions we ON we.id = te.workflow_execution_id "
    "LEFT JOIN {schema}.contexts c ON c.id = we.context_id "
    f"WHERE we.workflow_name = '{workload.AWS_WORKFLOW}' "
    "AND we.started_at > now() - interval '170 minutes' "
    "ORDER BY te.created_at"
)


class Run(providers.Run):
    """One run of the AWS workflow."""

    def __init__(self, tenant, rows):
        super().__init__(tenant, rows)
        first = rows[0]
        if not (first.get("provider_run") or self.result.get("run")):
            self.run = (workload.aws_run_id(tenant, self.fired)
                        if self.fired is not None else None)

    # No run of this workflow fails on purpose.
    refused = False

    def number(self):
        """The number of the run in its rows: the last part of its id, the
        fire time, or the milliseconds of a run by hand."""
        return str(self.run).rsplit(".", 1)[-1].lstrip("m")

    def overlaps(self, other):
        if None in (self.started, self.ended, other.started, other.ended):
            return False
        return self.started <= other.ended and other.started <= self.ended


def ended_runs(snapshot, tenant):
    """The ended, settled runs of a tenant that name themselves."""
    now = _shared.clock(snapshot)
    by_run = {}
    for row in snapshot.db(tenant, "aws_tasks"):
        by_run.setdefault(row.get("run_id"), []).append(row)
    found = []
    for rows in by_run.values():
        run = Run(tenant, rows)
        if run.status not in providers.TERMINAL or run.run is None:
            continue
        if run.ended is None or now - run.ended < providers.SETTLE_SECONDS:
            continue
        found.append(run)
    found.sort(key=lambda run: run.started or 0)
    return found


def runs_by_tenant(snapshot):
    return {tenant: ended_runs(snapshot, tenant) for tenant in _shared.workload_tenants(snapshot)}


def task_faults(snapshot, run):
    """What is wrong with the tasks of an ended run, from the server's rows
    alone."""
    faults = []
    if run.status != "Completed":
        errors = "; ".join(f"{name}: {row.get('error')}" for name, row in sorted(run.tasks.items())
                           if row.get("status") == "Failed")
        faults.append(f"{run.name()}: ended {run.status}, not Completed"
                      + (f" ({errors})" if errors else ""))
    disturbed = run.disturbed(snapshot)
    for task, provider in workload.AWS_TASKS:
        row = run.tasks.get(task)
        if row is None:
            faults.append(f"{run.name()}: no task {task} ({provider})")
            continue
        # A task that did not start (the task before it failed) has no line
        # of its own: the line of the run and of the failed task say it.
        if row.get("status") != "Completed" and row.get("status") in providers.TERMINAL:
            faults.append(f"{run.name()}: {task} ({provider}) ended {row.get('status')}, "
                          f"not Completed: {row.get('error')}")
        if row.get("status") != "Completed" or disturbed:
            continue
        if run.attempts(task) != 1:
            faults.append(f"{run.name()}: {task} ({provider}) took {run.attempts(task)} attempts "
                          f"with no disturbance: {row.get('error')}")
    return faults


def written(snapshot, run, others=()):
    """(faults, True when the snapshots of the Iceberg table were counted)
    of a completed run: what the run wrote, as the emulator gave it back.
    `others` are the other runs of the tenant."""
    faults = []
    if run.status != "Completed" or not run.result:
        return faults, False
    result = run.result
    bucket, database = aws_emulator.bucket(run.tenant), aws_emulator.database(run.tenant)
    if result.get("bucket") != bucket or result.get("database") != database:
        faults.append(f"{run.name()}: wrote in bucket {result.get('bucket')!r} and database "
                      f"{result.get('database')!r}, not in {bucket!r} and {database!r}")
    # s3: one object under the id of the run.
    wanted = [f"{run.run}.csv"]
    if result.get("s3_keys") != wanted:
        faults.append(f"{run.name()}: s3_list found {result.get('s3_keys')!r} after s3_put, "
                      f"not {wanted!r}")
    # glue: the table over the folder of the object.
    table = (result.get("glue_table"), result.get("glue_location"), result.get("glue_format"),
             result.get("glue_columns"))
    wanted_table = (workload.AWS_MARKS_TABLE, f"s3://{bucket}/scratch/marks/", "csv", ["run", "slot"])
    if table != wanted_table:
        faults.append(f"{run.name()}: glue_table gave back {table!r}, not {wanted_table!r}")
    # iceberg: one new snapshot, with one record, for each attempt of the
    # insert. A run next to a disturbance, or beside another run of the
    # tenant, does not give a count: the other insert is in the same table.
    before, after = result.get("lake_before"), result.get("lake_after")
    if not isinstance(before, int) or not isinstance(after, int):
        faults.append(f"{run.name()}: the snapshots of the Iceberg table were not counted "
                      f"(before {before!r}, after {after!r})")
        return faults, False
    if result.get("lake_operation") != "append" or str(result.get("lake_added_records")) != "1":
        faults.append(f"{run.name()}: the last snapshot after lake_append is "
                      f"{result.get('lake_operation')!r} with {result.get('lake_added_records')!r} "
                      "added records, not an append of 1")
    alone = not run.disturbed(snapshot) and not any(run.overlaps(other) for other in others
                                                    if other is not run)
    if not alone:
        if after <= before:
            faults.append(f"{run.name()}: the Iceberg table had {before} snapshots before "
                          f"lake_append and {after} after it")
        return faults, False
    attempts = run.attempts("lake_append")
    if after - before != attempts:
        faults.append(f"{run.name()}: the Iceberg table got {after - before} snapshots, the server "
                      f"recorded {attempts} attempt(s) of lake_append")
    return faults, True


def read_back(run):
    """The faults of a completed run: what its members read back, against
    the id of the run."""
    if run.status != "Completed" or not run.result:
        return []
    faults = []
    result = run.result
    if result.get("athena_state") != "SUCCEEDED":
        faults.append(f"{run.name()}: the query of athena_query ended "
                      f"{result.get('athena_state')!r}")
    wanted = [[run.run, run.number()]]
    if result.get("athena_rows") != wanted:
        faults.append(f"{run.name()}: s3_get read the rows {result.get('athena_rows')!r} from the "
                      f"result of athena_query, not {wanted!r}")
    return faults


def register(registry):
    _shared.need_clock(registry)
    registry.need_db("aws_tasks", TASKS_SQL)

    @registry.rule("providers_aws.run_once", "providers.aws_run_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each ended run of the AWS workflow ended completed; each task of the "
                         "s3, glue, athena and iceberg providers has one attempt with no "
                         "disturbance")
    def run_once(snapshot):
        runs = [run for found in runs_by_tenant(snapshot).values() for run in found]
        if not runs:
            return unknown("no run of the AWS workflow has ended in the window yet")
        faults = [fault for run in runs for fault in task_faults(snapshot, run)]
        if faults:
            return broken(f"{len(faults)} faults in {len(runs)} runs of the AWS workflow", faults)
        return holds(f"{len(runs)} runs ended completed, each of the {len(workload.AWS_TASKS)} "
                     "AWS tasks once for each attempt")

    @registry.rule("providers_aws.written_once", "providers.aws_written_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each completed run wrote in the bucket and the database of its tenant: "
                         "one object under its id, the Glue table over the object's folder, and "
                         "one Iceberg snapshot with one record for each attempt of the insert")
    def written_once(snapshot):
        faults, judged, counted = [], 0, 0
        for runs in runs_by_tenant(snapshot).values():
            for run in runs:
                if run.status != "Completed" or not run.result:
                    continue
                found, snapshots = written(snapshot, run, runs)
                faults.extend(found)
                judged += 1
                counted += 1 if snapshots else 0
        if faults:
            return broken(f"{len(faults)} faults in what {judged} completed runs wrote", faults)
        if not judged:
            return unknown("no run of the AWS workflow has completed in the window yet")
        return holds(f"{judged} completed runs: one object and the table each; {counted} of them "
                     "counted one Iceberg snapshot for each attempt")

    @registry.rule("providers_aws.read_back", "providers.aws_read_back", CHAPTER,
                   tolerates=("postgres_away",),
                   about="in each completed run, the Athena query found one row, the row with "
                         "the id of the run, and the s3 task read it from the result file")
    def read_back_rule(snapshot):
        faults, judged = [], 0
        for runs in runs_by_tenant(snapshot).values():
            for run in runs:
                if run.status != "Completed" or not run.result:
                    continue
                faults.extend(read_back(run))
                judged += 1
        if faults:
            return broken(f"{len(faults)} reads of {judged} completed runs did not give back the "
                          "row of the run", faults)
        if not judged:
            return unknown("no run of the AWS workflow has completed in the window yet")
        return holds(f"{judged} completed runs, each read back the row with its id")
