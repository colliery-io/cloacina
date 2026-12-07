"""Step definitions of the chapter "Providers" (CLOACINA-T-1394).

Each team runs one workflow whose tasks are members of six providers. The
first scenario starts a run by hand and reads what each provider task did;
the second waits for a scheduled run on a fire time where the receiver
answers an error on purpose (`suite/receiver.py`), and reads how the task
was retried. Both judge with the functions of the chapter's checker rules.

Channels that are not the public API, said where they are used:

- the task rows and the context of a run: the tenant's schema in Postgres,
  read with the query of the chapter's checker rules;
- the calls of the provider tasks: the receiver's list, through a
  port-forward;
- the disturbance record of the suite, so a run next to a disturbance is
  judged as the checker judges it.

A chapter's steps file names its chapter and its feature files; see
`chapters.py`.
"""

from __future__ import annotations

import json
import time
import uuid
from pathlib import Path

from .gherkin import StepRegistry
from .operations_steps import _forward_get
from .suite import engine, receiver, sources, workload
from .suite.rules import providers as rules

steps = StepRegistry()

CHAPTER = "providers"
FEATURES = ("features/providers/providers.feature",)

TEAMS = {"A": "team_a", "B": "team_b", "C": "team_c"}
TERMINAL = ("Completed", "Failed", "Cancelled")
RUN_WAIT_SECONDS = 600
# A planned error comes each fifteen minutes; its run then has to end.
PLANNED_WAIT_SECONDS = 25 * 60


def _wait(seconds, check, every=10):
    """Call `check` until it gives something true, for at most `seconds`."""
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() >= deadline:
            return value
        time.sleep(every)


def _rows(world, sql):
    raw = world.psql(f"SELECT coalesce(json_agg(q), '[]'::json) FROM ({sql}) q")
    try:
        return json.loads(raw) if raw else []
    except ValueError:
        raise AssertionError(f"the query did not answer with JSON: {raw[:200]}")


def _runs(world, tenant):
    """The runs of the provider workflow of a tenant, as the rules read them."""
    by_run = {}
    for row in _rows(world, rules.TASKS_SQL.replace("{schema}", tenant)):
        by_run.setdefault(row.get("run_id"), []).append(row)
    return [rules.Run(tenant, rows) for rows in by_run.values()]


def _calls(world):
    """(when the receiver started, (kind, run id) -> its calls)."""
    body = json.loads(_forward_get(world, receiver.NAME, receiver.PORT,
                                   f"{receiver.PATH}?since={int(time.time()) - 3 * 3600}"))
    return rules.calls_by_run(engine.Snapshot({"taken_at": time.time(), "receiver": {"body": body}}))


def _windows(world):
    """A snapshot that holds the disturbance record only."""
    record = Path(world.root) / "bdd-standing-report" / "disturbances.jsonl"
    return engine.Snapshot({"taken_at": time.time(),
                            "disturbances": sources.read_disturbances(str(record))})


def _run(world):
    tenant, execution = world.scratch["run"]
    found = next((run for run in _runs(world, tenant) if str(run.id) == str(execution)), None)
    assert found is not None, f"{tenant}: the run {execution} has no task row"
    return found


# --- Background ---------------------------------------------------------------

@steps.given("the standing workload runs for team A, team B and team C")
def bg_workload(world):
    world.ensure_workload()


@steps.given("the provider package of each team is in service")
def bg_package(world):
    for tenant in world.tenants:
        active = world.active_version(tenant, workload.PROVIDERS_PACKAGE, key=world.keys[tenant])
        assert active is not None and active.get("build_status") == "success", (
            f"{tenant}: {workload.PROVIDERS_PACKAGE} is not in service: {active}")


@steps.given("the provider receiver answers")
def bg_receiver(world):
    answer = json.loads(_forward_get(world, receiver.NAME, receiver.PORT, "/health"))
    assert answer.get("ok") is True, f"the provider receiver answered {answer}"


# --- Scenario 1 ---------------------------------------------------------------

@steps.when(r"team (A|B|C) starts the provider workflow by hand")
def start(world, team):
    tenant = TEAMS[team]
    tag = f"providers-{uuid.uuid4()}"
    _, body = world.api("POST",
                        f"/v1/tenants/{tenant}/workflows/{workload.PROVIDERS_WORKFLOW}/execute",
                        key=world.keys[tenant], body={"context": {workload.RUN_TAG_KEY: tag}},
                        expect=(200, 201, 202))
    execution = body.get("execution_id") if isinstance(body, dict) else None
    assert execution, f"starting the provider workflow gave no execution id: {str(body)[:200]}"
    world.scratch["run"] = (tenant, execution)
    world.note(f"{tenant}: run {execution}, tag {tag}")


@steps.then("the run of the provider workflow completes")
def completes(world):
    tenant, execution = world.scratch["run"]

    def status():
        code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                               key=world.keys[tenant], expect=None)
        return body.get("status") if code == 200 and isinstance(body, dict) else None

    _wait(RUN_WAIT_SECONDS, lambda: status() in TERMINAL)
    assert status() == "Completed", f"{tenant}: the run {execution} is {status()}"


@steps.then("each provider task of the run has one attempt")
def one_attempt(world):
    run = _run(world)
    world.note(f"{run.name()}: " + ", ".join(f"{task} {run.attempts(task)}"
                                             for task, _provider in workload.PROVIDER_TASKS))
    faults = rules.task_faults(_windows(world), run)
    assert not faults, "; ".join(faults)
    more = [task for task in workload.PROVIDER_CALLS.values() if run.attempts(task) != 1]
    assert not more, f"{run.name()}: more than one attempt of {', '.join(more)}"


@steps.then("the receiver got one HTTP call, one Slack call and one PagerDuty call of the run")
def one_call_each(world):
    run = _run(world)
    started, calls = _calls(world)
    counts = {kind: len(calls.get((kind, run.run), [])) for kind in sorted(workload.PROVIDER_CALLS)}
    world.note(f"{run.name()}: calls {counts}")
    assert all(count == 1 for count in counts.values()), f"{run.name()}: calls {counts}"
    faults, _counted = rules.call_faults(_windows(world), run, calls, started)
    assert not faults, "; ".join(faults)


@steps.then("the run read back what it wrote with Postgres, fs and DuckDB")
def reads_back(world):
    run = _run(world)
    faults, judged, apart = rules.read_back(_windows(world), run)
    world.note(f"{run.name()}: judged {', '.join(judged) or 'none'}; on two agents: "
               f"{', '.join(apart) or 'none'}; result {run.result}")
    assert not faults, "; ".join(faults)
    assert "postgres" in judged, f"{run.name()}: the run's context has no result"


# --- Scenario 2 ---------------------------------------------------------------

def _planned(world, tenant):
    """The ended runs of a tenant with a planned error that the receiver
    answered, with the calls."""
    _started, calls = _calls(world)
    found = []
    for run in _runs(world, tenant):
        if run.status not in TERMINAL or run.run is None:
            continue
        _faults, judged = rules.retry_faults(run, calls)
        if judged:
            found.append(run)
    return found, calls


@steps.when(r"a run of team (A|B|C) with a planned error of the receiver has ended")
def planned_run_ended(world, team):
    tenant = TEAMS[team]
    found = _wait(PLANNED_WAIT_SECONDS, lambda: _planned(world, tenant)[0], every=30)
    assert found, (f"{tenant}: no run with a planned error of the receiver ended in "
                   f"{PLANNED_WAIT_SECONDS // 60} minutes")
    world.note(f"{tenant}: {len(found)} run(s) with a planned error: "
               + "; ".join(run.name() for run in found))


@steps.then(r"each planned error of the receiver in team (A|B|C)'s runs was retried as the "
            r"contract of its provider says")
def retried(world, team):
    tenant = TEAMS[team]
    runs, calls = _planned(world, tenant)
    faults = [fault for run in runs for fault in rules.retry_faults(run, calls)[0]]
    assert not faults, "; ".join(faults)


@steps.then(r"the receiver got one call for each attempt of team (A|B|C)'s provider tasks")
def calls_match(world, team):
    tenant = TEAMS[team]
    started, calls = _calls(world)
    windows = _windows(world)
    faults, counted = [], 0
    for run in _runs(world, tenant):
        if run.status not in TERMINAL or run.run is None:
            continue
        found, tasks = rules.call_faults(windows, run, calls, started)
        faults.extend(found)
        counted += tasks
    world.note(f"{tenant}: {counted} provider tasks counted against the receiver's calls")
    assert not faults, "; ".join(faults)
    assert counted, f"{tenant}: no run has ended since the receiver started"
