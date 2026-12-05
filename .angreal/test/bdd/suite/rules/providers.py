"""Rules of the Providers row (CLOACINA-T-1394).

Each tenant runs `standing_providers` every five minutes: a workflow whose
tasks are members of six providers (postgres, http, slack, fs, duckdb,
pagerduty). A member prints no mark, so these rules count what each start
did:

- a call that the suite's receiver kept (`receiver.py`), for the HTTP, Slack
  and PagerDuty members. Each call holds the id of its run;
- a row in the tenant's table of the suite's Postgres pod, for the Postgres
  `execute` member. The `query` member counts the rows of the run, and the
  count is in the run's context.

The fs and DuckDB members have no count of their starts. The rules judge
their attempts, and that the read task gave back what the write task of the
same run wrote, when both ran on one agent: two agents of a tenant do not
share `/tmp`.

The receiver answers an error on purpose on some fire times
(`receiver.FAULTS`). `providers.retry` judges what each provider task did
then, against the contract of its provider: a 503 or a 500 is retried by the
retry policy of the task; a 429 is retried after its `Retry-After` time only
with `retry_on_429` set; a 429 with `retry_on_429` not set fails the task
with no retry, and that run ends Failed on purpose.

The scenarios of `features/providers/` show each promise once. These rules
judge every run, for every tenant.
"""

from __future__ import annotations

from .. import receiver, workload
from ..engine import broken, format_time, holds, parse_time, unknown
from . import _shared
from .run_once import short_task

CHAPTER = "providers"

TERMINAL = ("Completed", "Failed")
# A run is judged this long after it ended, so each of its calls is in the
# receiver's list of the same pass.
SETTLE_SECONDS = 60
# The disturbances that can give a task one more attempt, or lose a start.
DISTURBANCES = ("kill_agent", "restart_server", "postgres_away")
# The wait of a retry may be this much shorter than `Retry-After`: the
# receiver and the server do not read the same clock tick.
RETRY_AFTER_SLACK_SECONDS = 1.0
# The fault that fails a run on purpose: PagerDuty's 429 with no retry.
REFUSAL = "pagerduty_429"

# Each task of the workflow's runs of the last 170 minutes, with what names
# the run and what its provider tasks gave back.
TASKS_SQL = (
    "SELECT te.id AS task_id, we.id AS run_id, we.status AS run_status, "
    "we.started_at AS run_started_at, we.completed_at AS run_completed_at, "
    "te.task_name, te.status, te.attempt, te.fleet_agent_id, te.started_at, te.completed_at, "
    "left(coalesce(te.last_error, te.error_details, ''), 300) AS error, "
    "c.value::jsonb ->> 'scheduled_time' AS scheduled_time, "
    f"c.value::jsonb ->> '{workload.PROVIDERS_RUN_KEY}' AS provider_run, "
    f"c.value::jsonb -> '{workload.PROVIDERS_RESULT_KEY}' AS result "
    "FROM {schema}.task_executions te "
    "JOIN {schema}.workflow_executions we ON we.id = te.workflow_execution_id "
    "LEFT JOIN {schema}.contexts c ON c.id = we.context_id "
    f"WHERE we.workflow_name = '{workload.PROVIDERS_WORKFLOW}' "
    "AND we.started_at > now() - interval '170 minutes' "
    "ORDER BY te.created_at"
)


class Run:
    """One run of the provider workflow, with its tasks by their own names."""

    def __init__(self, tenant, rows):
        first = rows[0]
        self.tenant = tenant
        self.id = first.get("run_id")
        self.status = first.get("run_status")
        self.started = parse_time(first.get("run_started_at"))
        self.ended = parse_time(first.get("run_completed_at"))
        self.fired = parse_time(first.get("scheduled_time"))
        self.tasks = {short_task(row.get("task_name")): row for row in rows}
        result = first.get("result")
        self.result = result if isinstance(result, dict) else {}
        named = first.get("provider_run") or self.result.get("run")
        if not named and self.fired is not None:
            named = workload.provider_run_id(tenant, self.fired)
        self.run = named

    def name(self):
        fired = format_time(self.fired) if self.fired is not None else "by hand"
        return f"{self.tenant} run {str(self.id)[:8]} ({self.run}, fire time {fired})"

    def attempts(self, task):
        row = self.tasks.get(task)
        return max(1, int(row.get("attempt") or 1)) if row else 0

    def task_status(self, task):
        return (self.tasks.get(task) or {}).get("status")

    def agent(self, task):
        return (self.tasks.get(task) or {}).get("fleet_agent_id")

    def ran(self, task):
        """True when the task ran to an end: a task after a failed task has
        a row, and never started."""
        return self.task_status(task) in TERMINAL

    def planned(self, kind):
        """The names of the planned errors of the receiver for this run."""
        return receiver.planned_names(kind, self.run)

    @property
    def refused(self):
        """True when this run's `page` gets the 429 that is never retried."""
        return REFUSAL in self.planned(receiver.PAGERDUTY)

    def disturbed(self, snapshot):
        """True when a disturbance window overlaps the run."""
        if self.started is None:
            return False
        end = self.ended if self.ended is not None else self.started
        return any(window.overlaps(self.started, end)
                   for kind in DISTURBANCES for window in snapshot.windows(kind))


def ended_runs(snapshot, tenant):
    """The ended, settled runs of a tenant that name themselves."""
    now = _shared.clock(snapshot)
    by_run = {}
    for row in snapshot.db(tenant, "provider_tasks"):
        by_run.setdefault(row.get("run_id"), []).append(row)
    found = []
    for rows in by_run.values():
        run = Run(tenant, rows)
        if run.status not in TERMINAL or run.run is None:
            continue
        if run.ended is None or now - run.ended < SETTLE_SECONDS:
            continue
        found.append(run)
    found.sort(key=lambda run: run.started or 0)
    return found


def all_runs(snapshot):
    return [run for tenant in _shared.workload_tenants(snapshot)
            for run in ended_runs(snapshot, tenant)]


def calls_by_run(snapshot):
    """(when the receiver started, (kind, run id) -> its calls, oldest
    first)."""
    body = snapshot.receiver()
    found = {}
    for record in body.get("records") or []:
        if isinstance(record, dict):
            found.setdefault((record.get("kind"), record.get("run")), []).append(record)
    for records in found.values():
        records.sort(key=lambda record: record.get("received_at") or 0)
    return parse_time(body.get("started_at")), found


def task_faults(snapshot, run):
    """What is wrong with the tasks of an ended run, from the server's rows
    and the run's context alone."""
    faults = []
    wanted = "Failed" if run.refused else "Completed"
    if run.status != wanted:
        errors = "; ".join(f"{name}: {row.get('error')}" for name, row in sorted(run.tasks.items())
                           if row.get("status") == "Failed")
        faults.append(f"{run.name()}: ended {run.status}, not {wanted}"
                      + (f" ({errors})" if errors else ""))
    disturbed = run.disturbed(snapshot)
    for task, provider in workload.PROVIDER_TASKS:
        row = run.tasks.get(task)
        if row is None:
            faults.append(f"{run.name()}: no task {task} ({provider})")
            continue
        last = task == workload.PROVIDER_CALLS["pagerduty"]
        wanted_task = "Failed" if run.refused and last else "Completed"
        # A task that did not start (the task before it failed) has no line
        # of its own: the line of the run and of the failed task say it.
        if row.get("status") != wanted_task and row.get("status") in TERMINAL:
            faults.append(f"{run.name()}: {task} ({provider}) ended {row.get('status')}, "
                          f"not {wanted_task}: {row.get('error')}")
        if row.get("status") != "Completed":
            continue
        # The tasks that call the receiver are judged against its calls.
        if task in workload.PROVIDER_CALLS.values() or disturbed:
            continue
        if run.attempts(task) != 1:
            faults.append(f"{run.name()}: {task} ({provider}) took {run.attempts(task)} attempts "
                          f"with no disturbance: {row.get('error')}")
    starts = run.result.get("postgres_starts")
    if starts is not None and not disturbed and int(starts) != run.attempts("pg_write"):
        faults.append(f"{run.name()}: pg_write wrote {starts} rows, the server recorded "
                      f"{run.attempts('pg_write')} attempt(s)")
    return faults


def call_faults(snapshot, run, calls, receiver_started):
    """(what is wrong with the calls of an ended run, the number of tasks
    counted). A run the receiver did not see from its start is not counted."""
    if run.started is None or receiver_started is None or receiver_started > run.started:
        return [], 0
    faults = []
    counted = 0
    disturbed = run.disturbed(snapshot)
    for kind, task in sorted(workload.PROVIDER_CALLS.items()):
        if not run.ran(task):
            continue
        mine = calls.get((kind, run.run), [])
        counted += 1
        if len(mine) != run.attempts(task) and not disturbed:
            faults.append(f"{run.name()}: the receiver got {len(mine)} {kind} call(s), the server "
                          f"recorded {run.attempts(task)} attempt(s) of {task}")
        for record in mine:
            if not record.get("credential"):
                faults.append(f"{run.name()}: a {kind} call came with no credential")
                break
    return faults, counted


def retry_faults(run, calls):
    """(what is wrong with how a run's tasks were retried after a planned
    error, the number of planned errors judged)."""
    faults = []
    judged = 0
    for kind, task in sorted(workload.PROVIDER_CALLS.items()):
        mine = calls.get((kind, run.run), [])
        for fault in run.planned(kind):
            given = [record for record in mine if record.get("fault") == fault]
            if not given:
                # The receiver did not answer the error: it started again, or
                # the call never came. The rule of the calls judges that.
                continue
            judged += 1
            what = f"{run.name()}: {task} after {fault}"
            if fault == REFUSAL:
                if len(mine) != 1 or run.attempts(task) != 1:
                    faults.append(f"{what}: {len(mine)} call(s) and {run.attempts(task)} attempt(s); "
                                  "a 429 with `retry_on_429` not set is never retried")
                elif run.task_status(task) != "Failed":
                    faults.append(f"{what}: the task is {run.task_status(task)}, not Failed")
                continue
            later = [record for record in mine
                     if (record.get("received_at") or 0) > (given[0].get("received_at") or 0)]
            if not later:
                faults.append(f"{what}: no second call; the task is {run.task_status(task)} after "
                              f"{run.attempts(task)} attempt(s)")
                continue
            if run.task_status(task) != "Completed":
                faults.append(f"{what}: the task is {run.task_status(task)}, not Completed")
            if given[0].get("answered") == 429:
                waited = (later[0].get("received_at") or 0) - (given[0].get("received_at") or 0)
                if waited < receiver.RETRY_AFTER_SECONDS - RETRY_AFTER_SLACK_SECONDS:
                    faults.append(f"{what}: the retry came after {waited:.1f} s, before the "
                                  f"Retry-After time of {receiver.RETRY_AFTER_SECONDS} s")
    return faults, judged


def read_back(snapshot, run):
    """(faults, the providers judged, the providers whose two tasks ran on
    different agents) of a completed run."""
    faults, judged, apart = [], [], []
    if run.status != "Completed" or not run.result:
        return faults, judged, apart
    starts = run.result.get("postgres_starts")
    judged.append("postgres")
    if starts is None or int(starts) < 1:
        faults.append(f"{run.name()}: pg_read found {starts} rows of the run after pg_write")
    disturbed = run.disturbed(snapshot)
    for provider, (write, read) in sorted(workload.PROVIDER_FILE_PAIRS.items()):
        if not run.agent(write) or not run.agent(read):
            continue
        if run.agent(write) != run.agent(read):
            apart.append(provider)
            continue
        got = run.result.get("fs_read") if provider == "fs" else run.result.get("duck_read")
        wanted = run.run if provider == "fs" else [run.run]
        judged.append(provider)
        if got != wanted and not disturbed:
            faults.append(f"{run.name()}: {read} gave {got!r} after {write} wrote {run.run!r}, "
                          f"both on agent {run.agent(read)}")
    return faults, judged, apart


def register(registry):
    _shared.need_clock(registry)
    registry.need_db("provider_tasks", TASKS_SQL)

    @registry.rule("providers.run_once", "providers.run_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each ended run of the provider workflow ended completed (or failed, on "
                         "the fire time of the planned 429 of PagerDuty); each provider task has "
                         "one attempt with no disturbance; the Postgres task wrote one row for "
                         "each attempt")
    def run_once(snapshot):
        runs = all_runs(snapshot)
        if not runs:
            return unknown("no run of the provider workflow has ended in the window yet")
        faults = [fault for run in runs for fault in task_faults(snapshot, run)]
        refused = sum(1 for run in runs if run.refused)
        if faults:
            return broken(f"{len(faults)} faults in {len(runs)} runs of the provider workflow", faults)
        return holds(f"{len(runs)} runs, each provider task once for each attempt; "
                     f"{len(runs) - refused} ended completed, {refused} failed on the planned 429")

    @registry.rule("providers.calls", "providers.calls", CHAPTER,
                   tolerates=("postgres_away",),
                   about="for each ended run, the receiver got one HTTP, one Slack and one "
                         "PagerDuty call for each attempt of the task that calls it, each with "
                         "its credential")
    def calls(snapshot):
        started, by_run = calls_by_run(snapshot)
        runs = all_runs(snapshot)
        faults, counted = [], 0
        for run in runs:
            found, tasks = call_faults(snapshot, run, by_run, started)
            faults.extend(found)
            counted += tasks
        if faults:
            return broken(f"{len(faults)} faults in the calls of {counted} provider tasks", faults)
        if not counted:
            return unknown("no run has ended since the receiver started")
        return holds(f"{counted} provider tasks: the receiver got one call for each attempt")

    @registry.rule("providers.retry", "providers.retry", CHAPTER,
                   tolerates=("postgres_away",),
                   about="after a planned error of the receiver: a 503 and a 500 got a second "
                         "call and the task completed; a 429 with `retry_on_429` set got its "
                         "second call after the Retry-After time; a 429 with it not set got no "
                         "second call and the task failed")
    def retry(snapshot):
        _started, by_run = calls_by_run(snapshot)
        faults, judged = [], 0
        for run in all_runs(snapshot):
            found, count = retry_faults(run, by_run)
            faults.extend(found)
            judged += count
        if faults:
            return broken(f"{len(faults)} of {judged} planned errors were not retried as the "
                          "provider's contract says", faults)
        if not judged:
            return unknown("no run with a planned error of the receiver has ended yet")
        return holds(f"{judged} planned errors of the receiver, each retried as the provider's "
                     "contract says")

    @registry.rule("providers.read_back", "providers.read_back", CHAPTER,
                   tolerates=("postgres_away",),
                   about="in each completed run: the Postgres query found the row of the run; "
                         "the fs read and the DuckDB read gave back what the write of the run "
                         "wrote, when both tasks ran on one agent")
    def read_back_rule(snapshot):
        faults = []
        judged = {}
        apart = 0
        for run in all_runs(snapshot):
            found, providers, others = read_back(snapshot, run)
            faults.extend(found)
            apart += len(others)
            for provider in providers:
                judged[provider] = judged.get(provider, 0) + 1
        counts = ", ".join(f"{provider} {judged.get(provider, 0)}"
                           for provider in ("postgres", "fs", "duckdb"))
        note = f"; {apart} pairs ran on two agents and are not counted" if apart else ""
        if faults:
            return broken(f"{len(faults)} reads did not give back what the run wrote ({counts}{note})",
                          faults)
        if not all(judged.get(provider) for provider in ("postgres", "fs", "duckdb")):
            return unknown(f"not every provider has a read to judge yet ({counts}{note})")
        return holds(f"each read gave back what its run wrote ({counts}{note})")
