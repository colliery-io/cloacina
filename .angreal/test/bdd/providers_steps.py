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

from .gherkin import StepRegistry
from .step_helpers import (
    TEAMS,
    disturbance_snapshot,
    forward_get,
    start_tagged_run,
    tagged_run,
    tagged_run_completes,
    wait,
    workflow_runs,
)
from .suite import engine, receiver, workload
from .suite.rules import providers as rules
from .world import TERMINAL

steps = StepRegistry()

CHAPTER = "providers"
FEATURES = ("features/providers/providers.feature",)

# A planned error comes each fifteen minutes; its run then has to end.
PLANNED_WAIT_SECONDS = 25 * 60


def _calls(world):
    """(when the receiver started, (kind, run id) -> its calls)."""
    body = json.loads(forward_get(world, receiver.NAME, receiver.PORT,
                                   f"{receiver.PATH}?since={int(time.time()) - 3 * 3600}"))
    return rules.calls_by_run(engine.Snapshot({"taken_at": time.time(), "receiver": {"body": body}}))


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
    answer = json.loads(forward_get(world, receiver.NAME, receiver.PORT, "/health"))
    assert answer.get("ok") is True, f"the provider receiver answered {answer}"


# --- Scenario 1 ---------------------------------------------------------------

@steps.when(r"team (A|B|C) starts the provider workflow by hand")
def start(world, team):
    start_tagged_run(world, TEAMS[team], workload.PROVIDERS_WORKFLOW, f"providers-{uuid.uuid4()}")


@steps.then("the run of the provider workflow completes")
def completes(world):
    tagged_run_completes(world)


@steps.then("each provider task of the run has one attempt")
def one_attempt(world):
    run = tagged_run(world, rules)
    world.note(f"{run.name()}: " + ", ".join(f"{task} {run.attempts(task)}"
                                             for task, _provider in workload.PROVIDER_TASKS))
    faults = rules.task_faults(disturbance_snapshot(world), run)
    assert not faults, "; ".join(faults)
    more = [task for task in workload.PROVIDER_CALLS.values() if run.attempts(task) != 1]
    assert not more, f"{run.name()}: more than one attempt of {', '.join(more)}"


@steps.then("the receiver got one HTTP call, one Slack call and one PagerDuty call of the run")
def one_call_each(world):
    run = tagged_run(world, rules)
    started, calls = _calls(world)
    counts = {kind: len(calls.get((kind, run.run), [])) for kind in sorted(workload.PROVIDER_CALLS)}
    world.note(f"{run.name()}: calls {counts}")
    assert all(count == 1 for count in counts.values()), f"{run.name()}: calls {counts}"
    faults, _counted = rules.call_faults(disturbance_snapshot(world), run, calls, started)
    assert not faults, "; ".join(faults)


@steps.then("the run read back what it wrote with Postgres, fs and DuckDB")
def reads_back(world):
    run = tagged_run(world, rules)
    faults, judged, apart = rules.read_back(disturbance_snapshot(world), run)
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
    for run in workflow_runs(world, rules, tenant):
        if run.status not in TERMINAL or run.run is None:
            continue
        _faults, judged = rules.retry_faults(run, calls)
        if judged:
            found.append(run)
    return found, calls


@steps.when(r"a run of team (A|B|C) with a planned error of the receiver has ended")
def planned_run_ended(world, team):
    tenant = TEAMS[team]
    found = wait(PLANNED_WAIT_SECONDS, lambda: _planned(world, tenant)[0], every=30)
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
    windows = disturbance_snapshot(world)
    faults, counted = [], 0
    for run in workflow_runs(world, rules, tenant):
        if run.status not in TERMINAL or run.run is None:
            continue
        found, tasks = rules.call_faults(windows, run, calls, started)
        faults.extend(found)
        counted += tasks
    world.note(f"{tenant}: {counted} provider tasks counted against the receiver's calls")
    assert not faults, "; ".join(faults)
    assert counted, f"{tenant}: no run has ended since the receiver started"
