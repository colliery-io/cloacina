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
from . import _provider_runs, _shared

CHAPTER = "providers_aws"

TASKS_SQL = _provider_runs.tasks_sql(workload.AWS_WORKFLOW, workload.AWS_RUN_KEY,
                                     workload.AWS_RESULT_KEY)
SOURCE = "aws_tasks"


class Run(_provider_runs.Run):
    """One run of the AWS workflow."""

    WORKFLOW = workload.AWS_WORKFLOW
    TASKS = workload.AWS_TASKS
    run_id = staticmethod(workload.aws_run_id)

    def number(self):
        """The number of the run in its rows: the last part of its id, the
        fire time, or the milliseconds of a run by hand."""
        return str(self.run).rsplit(".", 1)[-1].lstrip("m")

    def overlaps(self, other):
        if None in (self.started, self.ended, other.started, other.ended):
            return False
        return self.started <= other.ended and other.started <= self.ended


def runs_by_tenant(snapshot):
    return {tenant: _provider_runs.runs(snapshot, tenant, SOURCE, Run)
            for tenant in _shared.workload_tenants(snapshot)}


task_faults = _provider_runs.task_faults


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
    # A run near the start of the query window does not give a count: a run
    # beside it can be out of the query (CLOACINA-T-1582).
    before, after = result.get("lake_before"), result.get("lake_after")
    if not isinstance(before, int) or not isinstance(after, int):
        faults.append(f"{run.name()}: the snapshots of the Iceberg table were not counted "
                      f"(before {before!r}, after {after!r})")
        return faults, False
    if result.get("lake_operation") != "append" or str(result.get("lake_added_records")) != "1":
        faults.append(f"{run.name()}: the last snapshot after lake_append is "
                      f"{result.get('lake_operation')!r} with {result.get('lake_added_records')!r} "
                      "added records, not an append of 1")
    alone = (_shared.neighbours_read(_shared.clock(snapshot), _provider_runs.WINDOW_SECONDS,
                                     run.started)
             and not run.disturbed(snapshot, service_away=False)
             and not any(run.overlaps(other) for other in others if other is not run))
    if not alone:
        if after <= before:
            faults.append(f"{run.name()}: the Iceberg table had {before} snapshots before "
                          f"lake_append and {after} after it")
        return faults, False
    if not _provider_runs.count_agrees(snapshot, run, "lake_append", after - before):
        faults.append(f"{run.name()}: the Iceberg table got {after - before} snapshots, the server "
                      f"recorded {run.attempts('lake_append')} attempt(s) of lake_append")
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
    registry.need_db(SOURCE, TASKS_SQL)

    @registry.rule("providers_aws.run_once", "providers.aws_run_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each ended run of the AWS workflow ended completed, or failed at an "
                         "AWS task while the AWS Emulator was stopped; each task of the s3, "
                         "glue, athena and iceberg providers has one attempt with no disturbance")
    def run_once(snapshot):
        runs = [run for found in runs_by_tenant(snapshot).values() for run in found]
        if not runs:
            return unknown("no run of the AWS workflow has ended in the window yet")
        faults = [fault for run in runs for fault in task_faults(snapshot, run)]
        if faults:
            return broken(f"{len(faults)} faults in {len(runs)} runs of the AWS workflow", faults)
        stopped = sum(1 for run in runs if run.status == "Failed")
        return holds(f"{len(runs)} runs, each of the {len(workload.AWS_TASKS)} AWS tasks once for "
                     f"each attempt; {len(runs) - stopped} ended completed, {stopped} failed "
                     "while the AWS Emulator was stopped")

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

    @registry.rule("providers_aws.service_away", "providers.service_away", CHAPTER,
                   tolerates=("postgres_away",),
                   about="while the AWS Emulator was stopped, an AWS task of an active run "
                         "failed after the attempts of its retry policy and the run ended "
                         "failed, or the run completed")
    def service_away(snapshot):
        return _provider_runs.away_verdict(snapshot, SOURCE, Run)

    @registry.rule("providers_aws.service_back", "providers.service_back", CHAPTER,
                   tolerates=("postgres_away",),
                   about="the first run of each tenant that started after the AWS Emulator was "
                         "back completed, wrote its object, its tables and its snapshot, and "
                         "read back the row with its id")
    def service_back(snapshot):
        return _provider_runs.back_verdict(
            snapshot, SOURCE, Run,
            lambda run, others: written(snapshot, run, others)[0] + read_back(run))
