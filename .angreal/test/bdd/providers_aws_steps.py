"""Step definitions of the chapter "Providers, AWS" (CLOACINA-T-1396).

Each team runs one workflow whose tasks are members of the s3, glue, athena
and iceberg providers, on the AWS Emulator of the suite. The scenario starts
a run by hand and reads what each task did. It judges with the functions of
the chapter's checker rules.

Channels that are not the public API, said where they are used:

- the task rows and the context of a run: the tenant's schema in Postgres,
  read with the query of the chapter's checker rules;
- the emulator's pod: its readiness, read with `kubectl`;
- the disturbance record of the suite, so a run next to a disturbance is
  judged as the checker judges it.

A chapter's steps file names its chapter and its feature files; see
`chapters.py`.
"""

from __future__ import annotations

import uuid

from .gherkin import StepRegistry
from .providers_steps import RUN_WAIT_SECONDS, TEAMS, TERMINAL, _rows, _wait, _windows
from .suite import aws_emulator, workload
from .suite.rules import providers_aws as rules

steps = StepRegistry()

CHAPTER = "providers_aws"
FEATURES = ("features/providers_aws/providers_aws.feature",)


def _runs(world, tenant):
    """The runs of the AWS workflow of a tenant, as the rules read them."""
    by_run = {}
    for row in _rows(world, rules.TASKS_SQL.replace("{schema}", tenant)):
        by_run.setdefault(row.get("run_id"), []).append(row)
    return [rules.Run(tenant, rows) for rows in by_run.values()]


def _run(world):
    tenant, execution = world.scratch["aws_run"]
    found = next((run for run in _runs(world, tenant) if str(run.id) == str(execution)), None)
    assert found is not None, f"{tenant}: the run {execution} has no task row"
    return found


# --- Background ---------------------------------------------------------------

@steps.given("the standing workload runs for team A, team B and team C")
def bg_workload(world):
    world.ensure_workload()


@steps.given("the AWS package of each team is in service")
def bg_package(world):
    for tenant in world.tenants:
        active = world.active_version(tenant, workload.AWS_PACKAGE, key=world.keys[tenant])
        assert active is not None and active.get("build_status") == "success", (
            f"{tenant}: {workload.AWS_PACKAGE} is not in service: {active}")


@steps.given("the AWS Emulator has the bucket of each team")
def bg_emulator(world):
    # The relay's readiness probe passes when the emulator has each bucket.
    found = world.kubectl_json("get", "deployment", aws_emulator.NAME, "-n", world.ns)
    ready = ((found or {}).get("status") or {}).get("readyReplicas") or 0
    assert ready >= 1, f"the pod of the AWS Emulator is not ready: {(found or {}).get('status')}"


# --- Scenario -----------------------------------------------------------------

@steps.when(r"team (A|B|C) starts the AWS workflow by hand")
def start(world, team):
    tenant = TEAMS[team]
    tag = f"providers-aws-{uuid.uuid4()}"
    _, body = world.api("POST",
                        f"/v1/tenants/{tenant}/workflows/{workload.AWS_WORKFLOW}/execute",
                        key=world.keys[tenant], body={"context": {workload.RUN_TAG_KEY: tag}},
                        expect=(200, 201, 202))
    execution = body.get("execution_id") if isinstance(body, dict) else None
    assert execution, f"starting the AWS workflow gave no execution id: {str(body)[:200]}"
    world.scratch["aws_run"] = (tenant, execution)
    world.note(f"{tenant}: run {execution}, tag {tag}")


@steps.then("the run of the AWS workflow completes")
def completes(world):
    tenant, execution = world.scratch["aws_run"]

    def status():
        code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                               key=world.keys[tenant], expect=None)
        return body.get("status") if code == 200 and isinstance(body, dict) else None

    _wait(RUN_WAIT_SECONDS, lambda: status() in TERMINAL)
    assert status() == "Completed", f"{tenant}: the run {execution} is {status()}"


@steps.then("each AWS provider task of the run has one attempt")
def one_attempt(world):
    run = _run(world)
    world.note(f"{run.name()}: " + ", ".join(f"{task} {run.attempts(task)}"
                                             for task, _provider in workload.AWS_TASKS))
    faults = rules.task_faults(_windows(world), run)
    assert not faults, "; ".join(faults)


@steps.then(r"the run wrote one object, the Glue table and one Iceberg snapshot in team "
            r"(A|B|C)'s bucket and database")
def wrote_once(world, team):
    run = _run(world)
    assert run.tenant == TEAMS[team], f"the run is of {run.tenant}"
    faults, counted = rules.written(_windows(world), run, _runs(world, run.tenant))
    world.note(f"{run.name()}: result {run.result}; snapshots counted: {counted}")
    assert not faults, "; ".join(faults)
    assert run.result, f"{run.name()}: the run's context has no result"


@steps.then("the run read back the row with its id from the result of the Athena query")
def reads_back(world):
    run = _run(world)
    faults = rules.read_back(run)
    assert not faults, "; ".join(faults)
    assert run.result.get("athena_rows"), f"{run.name()}: the run's context has no rows"
