"""Step definitions of the chapter "MySQL" (CLOACINA-T-1395), in the
Providers row.

Each team runs one workflow whose two provider tasks are members of the MySQL
provider. The first scenario starts a run by hand and reads what the tasks
did; the second waits for a scheduled run on a fire time where the MySQL pod
answers an error on purpose (`suite/mysql_pod.py`), and reads how the task
was retried. Both judge with the functions of the chapter's checker rules.

Channels that are not the public API, said where they are used:

- the task rows and the context of a run: the tenant's schema in Postgres,
  read with the query of the chapter's checker rules;
- the disturbance record of the suite, so a run next to a disturbance is
  judged as the checker judges it.

A chapter's steps file names its chapter and its feature files; see
`chapters.py`.
"""

from __future__ import annotations

import uuid

from .gherkin import StepRegistry
from .providers_steps import TEAMS, TERMINAL, _rows, _wait, _windows
from .suite import workload
from .suite.rules import mysql as rules

steps = StepRegistry()

CHAPTER = "mysql"
FEATURES = ("features/mysql/mysql.feature",)

RUN_WAIT_SECONDS = 600
# The planned error comes each thirty minutes; its run then has to end.
PLANNED_WAIT_SECONDS = 40 * 60


def _runs(world, tenant):
    """The runs of the MySQL workflow of a tenant, as the rules read them."""
    by_run = {}
    for row in _rows(world, rules.TASKS_SQL.replace("{schema}", tenant)):
        by_run.setdefault(row.get("run_id"), []).append(row)
    return [rules.Run(tenant, rows) for rows in by_run.values()]


def _run(world):
    tenant, execution = world.scratch["run"]
    found = next((run for run in _runs(world, tenant) if str(run.id) == str(execution)), None)
    assert found is not None, f"{tenant}: the run {execution} has no task row"
    return found


# --- Background ---------------------------------------------------------------

@steps.given("the standing workload runs for team A, team B and team C")
def bg_workload(world):
    world.ensure_workload()


@steps.given("the MySQL package of each team is in service")
def bg_package(world):
    for tenant in world.tenants:
        active = world.active_version(tenant, workload.MYSQL_PACKAGE, key=world.keys[tenant])
        assert active is not None and active.get("build_status") == "success", (
            f"{tenant}: {workload.MYSQL_PACKAGE} is not in service: {active}")


# --- Scenario 1 ---------------------------------------------------------------

@steps.when(r"team (A|B|C) starts the MySQL workflow by hand")
def start(world, team):
    tenant = TEAMS[team]
    tag = f"mysql-{uuid.uuid4()}"
    _, body = world.api("POST",
                        f"/v1/tenants/{tenant}/workflows/{workload.MYSQL_WORKFLOW}/execute",
                        key=world.keys[tenant], body={"context": {workload.RUN_TAG_KEY: tag}},
                        expect=(200, 201, 202))
    execution = body.get("execution_id") if isinstance(body, dict) else None
    assert execution, f"starting the MySQL workflow gave no execution id: {str(body)[:200]}"
    world.scratch["run"] = (tenant, execution)
    world.note(f"{tenant}: run {execution}, tag {tag}")


@steps.then("the run of the MySQL workflow completes")
def completes(world):
    tenant, execution = world.scratch["run"]

    def status():
        code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                               key=world.keys[tenant], expect=None)
        return body.get("status") if code == 200 and isinstance(body, dict) else None

    _wait(RUN_WAIT_SECONDS, lambda: status() in TERMINAL)
    assert status() == "Completed", f"{tenant}: the run {execution} is {status()}"


@steps.then("each MySQL task of the run has one attempt")
def one_attempt(world):
    run = _run(world)
    world.note(f"{run.name()}: " + ", ".join(f"{task} {run.attempts(task)}"
                                             for task in workload.MYSQL_TASKS))
    faults = rules.task_faults(_windows(world), run)
    assert not faults, "; ".join(faults)


@steps.then("the run read back one row that it wrote with MySQL")
def reads_back(world):
    run = _run(world)
    world.note(f"{run.name()}: result {run.result}")
    faults, counted = rules.row_faults(_windows(world), run)
    assert not faults, "; ".join(faults)
    assert counted, f"{run.name()}: the run's context has no count of its rows"
    assert run.count("mysql_starts") == 1, f"{run.name()}: {run.count('mysql_starts')} rows"


# --- Scenario 2 ---------------------------------------------------------------

def _planned(world, tenant):
    """The ended runs of a tenant that got the planned error of the MySQL
    pod, each with its faults."""
    windows = _windows(world)
    found = []
    for run in _runs(world, tenant):
        if run.status not in TERMINAL:
            continue
        faults, judged = rules.retry_faults(windows, run)
        if judged:
            found.append((run, faults))
    return found


@steps.when(r"a run of team (A|B|C) with the planned deadlock of the MySQL pod has ended")
def planned_run_ended(world, team):
    tenant = TEAMS[team]
    found = _wait(PLANNED_WAIT_SECONDS, lambda: _planned(world, tenant), every=30)
    assert found, (f"{tenant}: no run with the planned deadlock ended in "
                   f"{PLANNED_WAIT_SECONDS // 60} minutes")
    world.note(f"{tenant}: {len(found)} run(s) with the planned deadlock: "
               + "; ".join(run.name() for run, _faults in found))


@steps.then(r"the write task of each such run of team (A|B|C) has two attempts and two rows, "
            r"and the run completed")
def retried(world, team):
    faults = [fault for _run_, found in _planned(world, TEAMS[team]) for fault in found]
    assert not faults, "; ".join(faults)
