"""Rules of the MySQL tasks, in the Providers row (CLOACINA-T-1395).

Each tenant runs `standing_mysql` every five minutes: a workflow whose two
provider tasks are members of `cloacina-provider-mysql`. `my_write` calls a
stored procedure of the suite's MySQL pod (`mysql_pod.py`) that writes one
row for each call; `my_read` counts the rows of the run, and the count is in
the run's context. A member prints no mark, so the rows are the count of the
starts of `my_write`.

The provider has no retry of its own: an error of the server fails the
attempt, and the retry policy of the task starts it again. The disturbance
`provider_away` stops the MySQL pod; `mysql.service_away` and
`mysql.service_back` judge what the tasks did then.

The scenario of `features/mysql/` shows each promise once. These rules judge
every run, for every tenant.
"""

from __future__ import annotations

from .. import workload
from ..engine import broken, holds, unknown
from . import _provider_runs, _shared

CHAPTER = "mysql"

WRITE, READ = workload.MYSQL_TASKS

TASKS_SQL = _provider_runs.tasks_sql(workload.MYSQL_WORKFLOW, workload.MYSQL_RUN_KEY,
                                     workload.MYSQL_RESULT_KEY)
SOURCE = "mysql_tasks"


class Run(_provider_runs.Run):
    """One run of the MySQL workflow."""

    WORKFLOW = workload.MYSQL_WORKFLOW
    TASKS = tuple((task, "mysql") for task in workload.MYSQL_TASKS)
    run_id = staticmethod(workload.mysql_run_id)

    def count(self, key):
        """A count that `my_read` gave, or None when the run has none."""
        value = self.result.get(key)
        return int(value) if isinstance(value, (int, float)) else None


def all_runs(snapshot):
    return [run for tenant in _shared.workload_tenants(snapshot)
            for run in _provider_runs.runs(snapshot, tenant, SOURCE, Run)]


task_faults = _provider_runs.task_faults


def row_faults(snapshot, run):
    """(what is wrong with the rows of a completed run, True when the run is
    counted). A run with no count in its context is not counted."""
    starts = run.count("mysql_starts")
    if run.status != "Completed" or starts is None:
        return [], False
    if starts < 1:
        return [f"{run.name()}: {READ} found {starts} rows of the run after {WRITE}"], True
    if not _provider_runs.count_agrees(snapshot, run, WRITE, starts):
        return [f"{run.name()}: {WRITE} wrote {starts} rows, the server recorded "
                f"{run.attempts(WRITE)} attempt(s)"], True
    return [], True


def read_faults(snapshot, run):
    """What is wrong with what a completed run read back."""
    faults, counted = row_faults(snapshot, run)
    if not counted:
        faults.append(f"{run.name()}: the run has no count of its rows")
    return faults


def register(registry):
    _shared.need_clock(registry)
    registry.need_db(SOURCE, TASKS_SQL)

    @registry.rule("mysql.run_once", "providers.mysql_run_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each ended run of the MySQL workflow ended completed, or failed at a "
                         "MySQL task while the MySQL pod was stopped; each MySQL task has one "
                         "attempt with no disturbance")
    def run_once(snapshot):
        runs = all_runs(snapshot)
        if not runs:
            return unknown("no run of the MySQL workflow has ended in the window yet")
        faults = [fault for run in runs for fault in task_faults(snapshot, run)]
        if faults:
            return broken(f"{len(faults)} faults in {len(runs)} runs of the MySQL workflow", faults)
        stopped = sum(1 for run in runs if run.status == "Failed")
        return holds(f"{len(runs)} runs, each MySQL task once for each attempt; "
                     f"{len(runs) - stopped} ended completed, {stopped} failed while the MySQL "
                     "pod was stopped")

    @registry.rule("mysql.rows", "providers.mysql_rows", CHAPTER,
                   tolerates=("postgres_away",),
                   about="in each completed run, the MySQL query found the rows of the run: one "
                         "row for each attempt of the write task, with no disturbance")
    def rows(snapshot):
        faults, counted = [], 0
        for run in all_runs(snapshot):
            found, judged = row_faults(snapshot, run)
            faults.extend(found)
            counted += 1 if judged else 0
        if faults:
            return broken(f"{len(faults)} of {counted} runs do not have one row for each attempt",
                          faults)
        if not counted:
            return unknown("no completed run of the MySQL workflow has a count of its rows yet")
        return holds(f"{counted} completed runs, each with one row for each attempt of {WRITE}")

    @registry.rule("mysql.service_away", "providers.service_away", CHAPTER,
                   tolerates=("postgres_away",),
                   about="while the MySQL pod was stopped, a MySQL task of an active run failed "
                         "after the attempts of its retry policy and the run ended failed, or "
                         "the run completed")
    def service_away(snapshot):
        return _provider_runs.away_verdict(snapshot, SOURCE, Run)

    @registry.rule("mysql.service_back", "providers.service_back", CHAPTER,
                   tolerates=("postgres_away",),
                   about="the first run of each tenant that started after the MySQL pod was "
                         "back completed and read back one row for each attempt")
    def service_back(snapshot):
        return _provider_runs.back_verdict(snapshot, SOURCE, Run,
                                           lambda run, _others: read_faults(snapshot, run))
