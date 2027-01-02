"""End-to-end test of the revoke of a signing key while an agent runs a task of
a package that the key signed (CLOACINA-T-1748).

A server started with `--require-signatures` that sends its tasks to agents,
one agent, and the Rust fixture `fleet-long-task-rust`. Its task writes a start
line with the process id of its worker, holds its thread, and writes an end
line.

  1. A person cancels a run: the server tells the agent, and the agent ends the
     worker. The task writes no end line.
  2. An admin revokes the key of the package while a second run is at work. The
     same occurs, and the run has one `workflow_cancelled` event.

Requires Docker, cargo and openssl. Run with: `angreal test e2e signed-revoke`.
"""

import json
import os
import time
from pathlib import Path

import angreal  # type: ignore
from harness.binaries import PACKAGE_TARGET_DIR
from harness.cloacinactl import (
    cloacinactl,
    last_line,
    require_build,
    run_workflow,
    wait_execution,
)
from harness.fixtures import stage_fixture
from harness.fleet_stack import FleetStack
from harness.markers import marker_records
from harness.output import print_final_success, print_section_header
from harness.signing import make_key, server_key_env
from harness.waits import wait_for

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

FIXTURE = "fleet-long-task-rust"
WORKFLOW = "fleet_long_task_workflow"
# Longer than each wait for a cancel below: an end line then shows a task that
# nobody stopped.
TASK_SECONDS = 90
# A revoke has its effect in about two reconciler passes of 5 s.
STOP_SECONDS = 45
CANCEL_TAKEN = "the server cancelled a dispatch"


def _lines(marker: Path, event: str) -> list[int]:
    """The process ids of the lines of one event, in order."""
    records = marker_records(marker, event=str, at=int, pid=int)
    return [record["pid"] for record in records if record["event"] == event]


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


@test()
@e2e()
@angreal.command(
    name="signed-revoke",
    about="package signing e2e: a revoke of the key stops a task that an agent runs (CLOACINA-T-1748)",
    when_to_use=[
        "checking what a revoke of a signing key does with a task that runs on an agent",
        "checking that a cancel of a run stops its task on an agent",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
def signed_revoke():
    print_section_header("package signing revoke e2e")
    with FleetStack(
        "signed-revoke-e2e", 18079, 18999,
        server_env={**server_key_env(), "CLOACINA_REQUIRE_SIGNATURES": "true"},
    ) as stack:
        marker = stack.home / "long-task-marker.txt"
        key, public = make_key(stack.home, "trusted-key")
        cloacinactl(stack.home, "trusted-key", "add", "--pem-file", str(public), "--name", "revoke-e2e")
        _, out, _ = cloacinactl(stack.home, "-o", "json", "trusted-key", "list")
        key_id = json.loads(out)[0]["id"]

        _, out, _ = cloacinactl(
            stack.home, "package", "publish", str(stage_fixture(stack.home, FIXTURE)), "--sign", str(key),
            env={**os.environ, "CARGO_TARGET_DIR": str(PACKAGE_TARGET_DIR)},
        )
        require_build(stack.home, last_line(out), timeout_s=900.0)
        print("  ok: the signed package is built")
        agent_log = stack.start_agent(
            env={
                "FLEET_LONG_TASK_MARKER": str(marker),
                "FLEET_LONG_TASK_SECONDS": str(TASK_SECONDS),
            }
        )

        def run_until_the_task_starts(number: int) -> tuple[str, int]:
            """Start a run. Returns its id and the process id of its worker."""
            execution_id = run_workflow(stack.home, WORKFLOW)
            wait_for(
                "the task to start on the agent",
                lambda: len(_lines(marker, "start")) == number,
                timeout_s=120.0,
            )
            return execution_id, _lines(marker, "start")[-1]

        def require_stopped(what: str, number: int, execution_id: str, worker: int) -> None:
            """The run and its task are cancelled, and the worker is gone."""
            began = time.time()
            status = wait_execution(stack.home, execution_id, timeout_s=STOP_SECONDS)
            if status != "Cancelled":
                raise AssertionError(f"{what}: the run ended {status!r}")
            wait_for(
                f"{what}: the agent to end the worker {worker}",
                lambda: not _alive(worker),
                timeout_s=STOP_SECONDS,
                interval_s=0.5,
            )
            print(f"  ok: {what}: the run is Cancelled and the worker is gone after {time.time() - began:.0f} s")
            taken = stack.log_text(agent_log.name).count(CANCEL_TAKEN)
            if taken != number:
                raise AssertionError(f"{what}: the agent took {taken} cancels, expected {number}")
            statuses = [t["status"] for t in stack.tasks(execution_id)]
            if statuses != ["Cancelled"]:
                raise AssertionError(f"{what}: the tasks are {statuses}, expected one Cancelled")
            events = stack.database.text(
                "SELECT count(*) FROM public.execution_events "
                f"WHERE workflow_execution_id = '{execution_id}' AND event_type = 'workflow_cancelled';"
            )
            if events != "1":
                raise AssertionError(f"{what}: {events} workflow_cancelled events, expected 1")
            if _lines(marker, "end"):
                raise AssertionError(f"{what}: the task reached its end")

        execution_id, worker = run_until_the_task_starts(1)
        stack.api("POST", f"/v1/tenants/public/executions/{execution_id}/cancel", {})
        require_stopped("a cancel by a person", 1, execution_id, worker)

        execution_id, worker = run_until_the_task_starts(2)
        cloacinactl(stack.home, "trusted-key", "revoke", key_id, "--force")
        require_stopped("a revoke of the key", 2, execution_id, worker)

    print_final_success("package signing revoke e2e")
