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
from ..engine import Missing, broken, holds, parse_time, unknown
from . import _provider_runs, _shared

CHAPTER = "providers"

# The wait of a retry may be this much shorter than `Retry-After`: the
# receiver and the server do not read the same clock tick.
RETRY_AFTER_SLACK_SECONDS = 1.0
# The fault that fails a run on purpose: PagerDuty's 429 with no retry.
REFUSAL = "pagerduty_429"
# A planned 429 the receiver answered this long ago is of a run that has
# ended and settled: its run must be judged.
REFUSAL_SETTLE_SECONDS = 600

TASKS_SQL = _provider_runs.tasks_sql(workload.PROVIDERS_WORKFLOW, workload.PROVIDERS_RUN_KEY,
                                     workload.PROVIDERS_RESULT_KEY)
SOURCE = "provider_tasks"


class Run(_provider_runs.Run):
    """One run of the provider workflow."""

    WORKFLOW = workload.PROVIDERS_WORKFLOW
    TASKS = workload.PROVIDER_TASKS
    # The tasks that call the receiver are judged against its calls.
    COUNTED_ELSEWHERE = tuple(workload.PROVIDER_CALLS.values())
    run_id = staticmethod(workload.provider_run_id)

    def planned(self, kind):
        """The names of the planned errors of the receiver for this run."""
        return receiver.planned_names(kind, self.run)

    @property
    def refused(self):
        """True when this run's `page` gets the 429 that is never retried."""
        return REFUSAL in self.planned(receiver.PAGERDUTY)

    def wanted(self, task=None):
        last = task in (None, workload.PROVIDER_CALLS["pagerduty"])
        return "Failed" if self.refused and last else "Completed"


def all_runs(snapshot):
    """The ended, settled runs of each tenant that name themselves."""
    return [run for tenant in _shared.workload_tenants(snapshot)
            for run in _provider_runs.runs(snapshot, tenant, SOURCE, Run)]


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


def unjudged_refusals(snapshot, runs):
    """The runs the receiver answered the planned 429 that are not among
    `runs`: each is a fault, as a refusal no rule judges would hold the rule
    whatever the run did. Only calls old enough for their run to have
    settled, and young enough for its rows to be in the query."""
    try:
        records = snapshot.receiver().get("records") or []
    except Missing:
        return []
    now = _shared.clock(snapshot)
    judged = {run.run for run in runs}
    faults = []
    for record in records:
        if not isinstance(record, dict) or record.get("fault") != REFUSAL:
            continue
        age = now - float(record.get("received_at") or 0)
        if not REFUSAL_SETTLE_SECONDS <= age <= _provider_runs.LOOKBACK_SECONDS:
            continue
        if record.get("run") not in judged:
            judged.add(record.get("run"))
            faults.append(f"{record.get('run')}: the receiver answered the planned 429, and no "
                          "ended run of that id is judged")
    return faults


def task_faults(snapshot, run):
    """What is wrong with the tasks of an ended run, from the server's rows
    and the run's context alone."""
    faults = _provider_runs.task_faults(snapshot, run)
    starts = run.result.get("postgres_starts")
    if starts is not None and not _provider_runs.count_agrees(snapshot, run, "pg_write",
                                                               int(starts)):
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
    for kind, task in sorted(workload.PROVIDER_CALLS.items()):
        if not run.ran(task):
            continue
        mine = calls.get((kind, run.run), [])
        counted += 1
        if not _provider_runs.count_agrees(snapshot, run, task, len(mine)):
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
    for provider, (write, read) in sorted(workload.PROVIDER_FILE_PAIRS.items()):
        if not run.agent(write) or not run.agent(read):
            continue
        if run.agent(write) != run.agent(read):
            apart.append(provider)
            continue
        got = run.result.get("fs_read") if provider == "fs" else run.result.get("duck_read")
        wanted = run.run if provider == "fs" else [run.run]
        judged.append(provider)
        if got != wanted and not run.disturbed(snapshot, read):
            faults.append(f"{run.name()}: {read} gave {got!r} after {write} wrote {run.run!r}, "
                          f"both on agent {run.agent(read)}")
    return faults, judged, apart


def register(registry):
    _shared.need_clock(registry)
    registry.need_db(SOURCE, TASKS_SQL)

    @registry.rule("providers.run_once", "providers.run_once", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each ended run of the provider workflow ended completed (or failed: "
                         "on the fire time of the planned 429 of PagerDuty, or at a task whose "
                         "service was stopped); each provider task has one attempt with no "
                         "disturbance; the Postgres task wrote one row for each attempt")
    def run_once(snapshot):
        runs = all_runs(snapshot)
        if not runs:
            return unknown("no run of the provider workflow has ended in the window yet")
        faults = [fault for run in runs for fault in task_faults(snapshot, run)]
        faults.extend(unjudged_refusals(snapshot, runs))
        if faults:
            return broken(f"{len(faults)} faults in {len(runs)} runs of the provider workflow", faults)
        failed = sum(1 for run in runs if run.status == "Failed")
        refused = sum(1 for run in runs if run.refused and run.status == "Failed")
        return holds(f"{len(runs)} runs, each provider task once for each attempt; "
                     f"{len(runs) - failed} ended completed, {refused} failed on the planned 429"
                     + (f", {failed - refused} failed while a service was stopped"
                        if failed > refused else ""))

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

    @registry.rule("providers.service_away", "providers.service_away", CHAPTER,
                   tolerates=("postgres_away",),
                   about="while the receiver or the Postgres pod of the provider tasks was "
                         "stopped, a task that needs it failed after the attempts of its retry "
                         "policy and the run ended failed, or the run completed; each other "
                         "provider task of the run has one attempt")
    def service_away(snapshot):
        return _provider_runs.away_verdict(snapshot, SOURCE, Run)

    @registry.rule("providers.service_back", "providers.service_back", CHAPTER,
                   tolerates=("postgres_away",),
                   about="the first run of each tenant that started after the receiver or the "
                         "Postgres pod was back completed, and its reads gave back what it wrote")
    def service_back(snapshot):
        return _provider_runs.back_verdict(snapshot, SOURCE, Run,
                                           lambda run, _others: read_back(snapshot, run)[0])
