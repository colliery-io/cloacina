"""What more than one chapter's steps need.

A steps file does not import another steps file: what two chapters share is
here. The files of `harness/` are for the lanes; the unit tests of the suite
load the steps without them, so nothing here imports them.
"""

import json
import socket
import subprocess
import time
import urllib.request
from pathlib import Path

from .suite import disturb, engine, sources, workload
from .world import TERMINAL

# The teams, as the feature files name them.
TEAMS = {"A": "team_a", "B": "team_b", "C": "team_c"}
# Where each data job writes the interval it was given.
INTERVAL_KEYS = {"standing_rollup": "standing_rollup_done", "standing_extract": "standing_extract_loaded"}
# The record of the disturbance runner, below the root of the repository.
REPORT_DIR = "bdd-standing-report"
RUN_WAIT_SECONDS = 600


def wait(seconds, check, every=5):
    """Call `check` until it gives something true, for at most `seconds`."""
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() >= deadline:
            return value
        time.sleep(every)


def psql_rows(world, sql):
    """The rows of one SELECT in the deployment's postgres, as dictionaries."""
    raw = world.psql(f"SELECT coalesce(json_agg(q), '[]'::json) FROM ({sql}) q;")
    try:
        return json.loads(raw) if raw else []
    except json.JSONDecodeError as exc:
        raise AssertionError(f"postgres did not answer with JSON: {raw[:300]}") from exc


# --- runs through the API ------------------------------------------------------

def start_run(world, tenant, workflow, context, priority=None):
    """Start a run with the tenant's write key. Returns the answer, which has
    an `execution_id`."""
    body = {"context": context}
    if priority is not None:
        body["priority"] = priority
    _, answer = world.api("POST", f"/v1/tenants/{tenant}/workflows/{workflow}/execute",
                          key=world.keys[tenant], body=body, expect=(200, 201, 202))
    execution = answer.get("execution_id") if isinstance(answer, dict) else None
    assert execution, f"starting {workflow} in {tenant} gave no execution id: {str(answer)[:200]}"
    return answer


def run_status(world, tenant, execution):
    """The status of a run, or None when the API does not give one."""
    code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                           key=world.keys[tenant], expect=None)
    return body.get("status") if code == 200 and isinstance(body, dict) else None


def wait_run(world, tenant, execution, seconds, every=5):
    """Wait until the run ends. Returns its last status."""
    wait(seconds, lambda: run_status(world, tenant, execution) in TERMINAL, every=every)
    return run_status(world, tenant, execution)


def run_tasks(world, tenant, execution):
    """The task rows of a run, from the API."""
    _, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}/tasks",
                        key=world.keys[tenant], expect=(200,))
    return (body or {}).get("tasks") or []


def wait_run_end(world, tenant, execution, timeout_s=300, *, key=None, ended=TERMINAL):
    """Wait until the status of the run is in `ended`, and return it. Raises
    when it is not in `timeout_s`. `key` is the tenant's write key unless given."""
    last = None

    def reached():
        nonlocal last
        code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                               key=key or world.keys[tenant], expect=None)
        if code == 200 and isinstance(body, dict):
            last = body.get("status")
        return last in ended

    assert wait(timeout_s, reached, every=3), (
        f"run {execution} of {tenant} did not reach {sorted(ended)} in {timeout_s} s; last status {last!r}")
    return last


# --- a provider workflow that a chapter starts by hand --------------------------

def start_tagged_run(world, tenant, workflow, tag):
    """Start a run with a run tag. The later steps read it from `scratch["run"]`."""
    execution = start_run(world, tenant, workflow, {workload.RUN_TAG_KEY: tag})["execution_id"]
    world.scratch["run"] = (tenant, execution)
    world.note(f"{tenant}: run {execution}, tag {tag}")


def tagged_run_completes(world):
    """The run of `start_tagged_run` ends Completed."""
    tenant, execution = world.scratch["run"]
    status = wait_run(world, tenant, execution, RUN_WAIT_SECONDS, every=10)
    assert status == "Completed", f"{tenant}: the run {execution} is {status}"


def workflow_runs(world, rules, tenant):
    """The runs that the chapter's `rules.TASKS_SQL` finds, as the rules read them."""
    by_run = {}
    for row in psql_rows(world, rules.TASKS_SQL.replace("{schema}", tenant)):
        by_run.setdefault(row.get("run_id"), []).append(row)
    return [rules.Run(tenant, run_rows) for run_rows in by_run.values()]


def tagged_run(world, rules):
    """The run of `start_tagged_run`, as the chapter's rules read it."""
    tenant, execution = world.scratch["run"]
    found = next((run for run in workflow_runs(world, rules, tenant) if str(run.id) == str(execution)), None)
    assert found is not None, f"{tenant}: the run {execution} has no task row"
    return found


# --- disturbances ----------------------------------------------------------------

def disturbance_snapshot(world):
    """A snapshot that holds the disturbance record only."""
    record = Path(world.root) / REPORT_DIR / "disturbances.jsonl"
    return engine.Snapshot({"taken_at": time.time(),
                            "disturbances": sources.read_disturbances(str(record))})


def disturbance_runner(world):
    """The runner of the disturbance schedule (CLOACINA-T-1109), on the suite's
    own cluster. It writes each disturbance to the disturbance record."""
    runner = world.scratch.get("runner")
    if runner is None:
        report_dir = Path(world.root) / REPORT_DIR
        hostdir = Path(world.kubeconfig).parent
        runner = disturb.Runner(
            # Refuses any kubeconfig but the suite's own.
            disturb.Kube(str(world.kubeconfig)),
            disturb.Api(world.base_url),
            dict(world.keys),
            disturb.Record(str(report_dir / "disturbances.jsonl"),
                           str(report_dir / "disturbance-log.jsonl")),
            read_keys=dict(world.checker_keys) or None,
            stop_path=str(hostdir / "disturb.stop"),
            lock_path=str(hostdir / "disturb.lock"),
            out=world.note,
        )
        world.scratch["runner"] = runner
    return runner


# --- port-forwards ---------------------------------------------------------------

def free_port():
    """A TCP port of this machine that nothing uses."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def forward_get(world, service, remote_port, path):
    """GET `path` of a Service of the deployment's namespace, through a port-forward."""
    port = free_port()
    forward = subprocess.Popen(["kubectl", "port-forward", f"svc/{service}", f"{port}:{remote_port}",
                                "-n", world.ns], env=world._kube_env(),
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.time() + 20
        while True:
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=5) as answer:
                    return answer.read().decode("utf-8", "replace")
            except OSError:
                if time.time() >= deadline:
                    raise AssertionError(f"no answer from svc/{service}:{remote_port}{path} "
                                         "through a port-forward")
                time.sleep(1)
    finally:
        forward.terminate()
