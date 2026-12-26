"""Step definitions of the chapter "MySQL" (CLOACINA-T-1395), in the
Providers row.

Each team runs one workflow whose two provider tasks are members of the MySQL
provider. The scenario starts a run by hand and reads what the tasks did. It
judges with the functions of the chapter's checker rules.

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
from .step_helpers import (
    TEAMS,
    disturbance_snapshot,
    start_tagged_run,
    tagged_run,
    tagged_run_completes,
)
from .suite import workload
from .suite.rules import mysql as rules

steps = StepRegistry()

CHAPTER = "mysql"
FEATURES = ("features/mysql/mysql.feature",)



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


# --- The scenario -------------------------------------------------------------

@steps.when(r"team (A|B|C) starts the MySQL workflow by hand")
def start(world, team):
    start_tagged_run(world, TEAMS[team], workload.MYSQL_WORKFLOW, f"mysql-{uuid.uuid4()}")


@steps.then("the run of the MySQL workflow completes")
def completes(world):
    tagged_run_completes(world)


@steps.then("each MySQL task of the run has one attempt")
def one_attempt(world):
    run = tagged_run(world, rules)
    world.note(f"{run.name()}: " + ", ".join(f"{task} {run.attempts(task)}"
                                             for task in workload.MYSQL_TASKS))
    faults = rules.task_faults(disturbance_snapshot(world), run)
    assert not faults, "; ".join(faults)


@steps.then("the run read back one row that it wrote with MySQL")
def reads_back(world):
    run = tagged_run(world, rules)
    world.note(f"{run.name()}: result {run.result}")
    faults, counted = rules.row_faults(disturbance_snapshot(world), run)
    assert not faults, "; ".join(faults)
    assert counted, f"{run.name()}: the run's context has no count of its rows"
    assert run.count("mysql_starts") == 1, f"{run.name()}: {run.count('mysql_starts')} rows"
