"""Rules of the MySQL tasks, in the Providers row (CLOACINA-T-1395).

Each tenant runs `standing_mysql` every five minutes: a workflow whose two
provider tasks are members of `cloacina-provider-mysql`. `my_write` calls a
stored procedure of the suite's MySQL pod (`mysql_pod.py`) that writes one
row for each call; `my_read` counts the rows of the run, and the count is in
the run's context. A member prints no mark, so the rows are the count of the
starts of `my_write`.

The procedure answers the first call of a run with MySQL's deadlock error on
some fire times (`mysql_pod.planned`), after it wrote the row. The provider
has no retry of its own: the attempt fails, and the retry policy of the task
starts it again. `providers.mysql_retry` judges that: two attempts, two
rows, and the task and the run completed.

The scenarios of `features/mysql/` show each promise once. These rules judge
every run, for every tenant.
"""

from __future__ import annotations

from .. import mysql_pod, workload
from ..engine import broken, holds, unknown
from . import _shared, providers

CHAPTER = "mysql"

WRITE, READ = workload.MYSQL_TASKS

# Each task of the workflow's runs of the last 170 minutes, with what names
# the run and what its MySQL tasks gave back. The columns are those of
# `providers.TASKS_SQL`, so `providers.Run` reads them.
TASKS_SQL = (
    "SELECT te.id AS task_id, we.id AS run_id, we.status AS run_status, "
    "we.started_at AS run_started_at, we.completed_at AS run_completed_at, "
    "te.task_name, te.status, te.attempt, te.fleet_agent_id, te.started_at, te.completed_at, "
    "left(coalesce(te.last_error, te.error_details, ''), 300) AS error, "
    "c.value::jsonb ->> 'scheduled_time' AS scheduled_time, "
    f"c.value::jsonb ->> '{workload.MYSQL_RUN_KEY}' AS provider_run, "
    f"c.value::jsonb -> '{workload.MYSQL_RESULT_KEY}' AS result "
    "FROM {schema}.task_executions te "
    "JOIN {schema}.workflow_executions we ON we.id = te.workflow_execution_id "
    "LEFT JOIN {schema}.contexts c ON c.id = we.context_id "
    f"WHERE we.workflow_name = '{workload.MYSQL_WORKFLOW}' "
    "AND we.started_at > now() - interval '170 minutes' "
    "ORDER BY te.created_at"
)


class Run(providers.Run):
    """One run of the MySQL workflow, with its tasks by their own names."""

    def __init__(self, tenant, rows):
        super().__init__(tenant, rows)
        if not (rows[0].get("provider_run") or self.result.get("run")) and self.fired is not None:
            self.run = workload.mysql_run_id(tenant, self.fired)

    @property
    def with_fault(self):
        """True when the procedure answers the first call of this run with
        the planned error."""
        return mysql_pod.planned(self.run)

    def count(self, key):
        """A count that `my_read` gave, or None when the run has none."""
        value = self.result.get(key)
        return int(value) if isinstance(value, (int, float)) else None


def ended_runs(snapshot, tenant):
    """The ended, settled runs of a tenant that name themselves."""
    now = _shared.clock(snapshot)
    by_run = {}
    for row in snapshot.db(tenant, "mysql_tasks"):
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


def all_runs(snapshot):
    return [run for tenant in _shared.workload_tenants(snapshot)
            for run in ended_runs(snapshot, tenant)]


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
    for task in workload.MYSQL_TASKS:
        row = run.tasks.get(task)
        if row is None:
            faults.append(f"{run.name()}: no task {task}")
            continue
        # A task that did not start (the task before it failed) has no line
        # of its own: the line of the run and of the failed task say it.
        if row.get("status") == "Failed":
            faults.append(f"{run.name()}: {task} ended Failed: {row.get('error')}")
        if row.get("status") != "Completed" or disturbed:
            continue
        # The retry rule judges the write task of a run with the planned error.
        if task == WRITE and run.with_fault:
            continue
        if run.attempts(task) != 1:
            faults.append(f"{run.name()}: {task} took {run.attempts(task)} attempts with no "
                          f"disturbance: {row.get('error')}")
    return faults


def row_faults(snapshot, run):
    """(what is wrong with the rows of a completed run, True when the run is
    counted). A run with no count in its context is not counted."""
    starts = run.count("mysql_starts")
    if run.status != "Completed" or starts is None:
        return [], False
    if starts < 1:
        return [f"{run.name()}: {READ} found {starts} rows of the run after {WRITE}"], True
    if starts != run.attempts(WRITE) and not run.disturbed(snapshot):
        return [f"{run.name()}: {WRITE} wrote {starts} rows, the server recorded "
                f"{run.attempts(WRITE)} attempt(s)"], True
    return [], True


def retry_faults(snapshot, run):
    """(what is wrong with how `my_write` was retried after the planned
    error, True when the run is judged). A run is judged when the database
    gave the error: its context counts a row with the error, or the task
    failed with the error's text."""
    if not run.with_fault:
        return [], False
    gave = run.count("mysql_faults")
    status = run.task_status(WRITE)
    error = str((run.tasks.get(WRITE) or {}).get("error") or "")
    what = f"{run.name()}: {WRITE} after the planned {mysql_pod.FAULT}"
    if status == "Failed" and mysql_pod.FAULT_TEXT in error:
        return [f"{what}: the task is Failed after {run.attempts(WRITE)} attempt(s); the retry "
                "policy of the task did not start it again to a completed attempt"], True
    if not gave:
        # The database did not give the error (a new pod with no row of the
        # run, an older procedure), or the run did not get to `my_read`.
        return [], False
    faults = []
    if status != "Completed":
        faults.append(f"{what}: the task is {status}, not Completed")
    if run.status != "Completed":
        faults.append(f"{what}: the run ended {run.status}, not Completed")
    if gave != 1:
        faults.append(f"{what}: {gave} calls got the error; only the first call of a run gets it")
    if not run.disturbed(snapshot):
        if run.attempts(WRITE) != 2:
            faults.append(f"{what}: {run.attempts(WRITE)} attempt(s); one error gives two attempts")
        starts = run.count("mysql_starts")
        if starts != 2:
            faults.append(f"{what}: {starts} rows; the failed attempt and the retry write one "
                          "row each")
    elif run.attempts(WRITE) < 2:
        faults.append(f"{what}: {run.attempts(WRITE)} attempt(s); an error gives a second attempt")
    return faults, True


def register(registry):
    _shared.need_clock(registry)
    registry.need_db("mysql_tasks", TASKS_SQL)

    @registry.rule("mysql.run_once", "providers.mysql_run_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each ended run of the MySQL workflow ended completed; each MySQL task "
                         "has one attempt with no disturbance, but for the write task of a run "
                         "with the planned deadlock")
    def run_once(snapshot):
        runs = all_runs(snapshot)
        if not runs:
            return unknown("no run of the MySQL workflow has ended in the window yet")
        faults = [fault for run in runs for fault in task_faults(snapshot, run)]
        if faults:
            return broken(f"{len(faults)} faults in {len(runs)} runs of the MySQL workflow", faults)
        return holds(f"{len(runs)} runs ended completed, each MySQL task once for each attempt")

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

    @registry.rule("mysql.retry", "providers.mysql_retry", CHAPTER,
                   tolerates=("postgres_away",),
                   about="after the planned deadlock of the MySQL pod, the write task has two "
                         "attempts and two rows, and the task and the run completed")
    def retry(snapshot):
        faults, judged = [], 0
        for run in all_runs(snapshot):
            found, counted = retry_faults(snapshot, run)
            faults.extend(found)
            judged += 1 if counted else 0
        if faults:
            return broken(f"{len(faults)} faults in {judged} runs with the planned deadlock",
                          faults)
        if not judged:
            return unknown("no run with the planned deadlock of the MySQL pod has ended yet")
        return holds(f"{judged} planned deadlocks, each retried by the retry policy of the task "
                     "to a completed run")
