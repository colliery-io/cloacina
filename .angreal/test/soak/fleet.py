"""Execution-agent fleet soak (CLOACINA-T-0635).

Stands up the full fleet as host subprocesses — Postgres, `cloacina-server`
(routing `**=fleet`), `cloacina-compiler`, and N `cloacina-agent`s — compiles a
workflow, then drives sustained load through the fleet for a fixed duration
while sampling `/metrics`. The point is to surface *slow* problems that
unit/integration tests miss:

- **Roster drift / leaks** — agents falsely evicted, or dead entries lingering.
- **Stuck in-flight work** — executions that never reconcile.
- **Outbox growth** — `delivery_outbox` rows that pile up instead of draining.
- **Lost work** — submitted executions that never complete.

Stability criteria checked at the end:

- every submitted execution Completed (no lost / stuck work),
- `cloacina_fleet_agents_evicted_total` == 0 (no roster drift — agents stayed
  healthy under load),
- `cloacina_fleet_work_reassigned_total` == 0 (no spurious reclaim),
- `cloacina_delivery_outbox_open` drains to 0 (no stuck push queue),
- `cloacina_active_tasks` / `cloacina_active_workflows` drain to 0,
- all agent processes still alive.

Tunable via env (defaults in parens):
  CLOACINA_SOAK_FLEET_DURATION_S        sustained-load seconds (120)
  CLOACINA_SOAK_FLEET_AGENTS            agent count (3)
  CLOACINA_SOAK_FLEET_CONCURRENCY       per-agent max-concurrency (2)
  CLOACINA_SOAK_FLEET_SLEEP_S           per-task sleep, i.e. work duration (1)
  CLOACINA_SOAK_FLEET_TARGET_INFLIGHT   executions kept outstanding (agents×conc×2)
"""

import json
import os
import re
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path

import angreal  # type: ignore
from harness.postgres import run_database

from .._utils import print_final_success, print_section_header
from ..e2e.compiler import (
    REPO_ROOT,
    _assert_ports_free,
    _cloacinactl,
    _kill,
    _poll_build_status,
    _poll_execution_status,
    _poll_run_workflow,
    _stage_fixture,
    _upload,
    _wait_http,
)

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
soak = angreal.command_group(name="soak", about="sustained-load soak tests")

# A workload with real per-task duration (sleeps `sleep_seconds`) so tasks are
# genuinely in-flight concurrently — a noop completes between samples and never
# loads the fleet. CLOACINA-T-0635.
FIXTURE_SRC = "fleet-slow-rust"
WORKFLOW_NAME = "fleet_slow_workflow"

DURATION_S = int(os.environ.get("CLOACINA_SOAK_FLEET_DURATION_S", "120"))
AGENTS = int(os.environ.get("CLOACINA_SOAK_FLEET_AGENTS", "3"))
CONCURRENCY = int(os.environ.get("CLOACINA_SOAK_FLEET_CONCURRENCY", "2"))
# Per-task sleep (seconds). Long enough that tasks overlap and saturate the
# fleet; short enough that the backlog drains quickly at the end.
SLEEP_SECONDS = int(os.environ.get("CLOACINA_SOAK_FLEET_SLEEP_S", "1"))
# Keep this many executions outstanding (closed loop) so the fleet stays
# saturated for the whole run instead of draining between submits. Defaults to
# 2× total capacity (agents × concurrency) — enough to keep every slot busy
# plus a small queue, without an ever-growing backlog.
TARGET_INFLIGHT = int(
    os.environ.get("CLOACINA_SOAK_FLEET_TARGET_INFLIGHT", str(AGENTS * CONCURRENCY * 2))
)


def _scrape(url: str) -> str:
    """Fetch the Prometheus text exposition; '' on transient failure."""
    try:
        with urllib.request.urlopen(url, timeout=5) as r:
            return r.read().decode()
    except Exception:
        return ""


def _metric(text: str, name: str, contains: str | None = None) -> float:
    """Sum every series for `name` (handles unlabeled `name v` and labeled
    `name{...} v`), optionally only lines containing `contains`."""
    total = 0.0
    for line in text.splitlines():
        if line.startswith("#"):
            continue
        if not (line.startswith((name + " ", name + "{"))):
            continue
        if contains is not None and contains not in line:
            continue
        m = re.search(r"([0-9.eE+-]+)\s*$", line)
        if m:
            try:
                total += float(m.group(1))
            except ValueError:
                pass
    return total


def _run_once(home: Path, context: str | None = None) -> str | None:
    """Submit one workflow run (optionally with a `--context` file); return the
    execution id (bare `println!` line) or None on a non-zero exit."""
    extra = ("--context", context) if context else ()
    code, out, _ = _cloacinactl(
        home, "-o", "json", "workflow", "run", WORKFLOW_NAME, *extra, check=False
    )
    if code != 0 or not out.strip():
        return None
    tail = out.strip().splitlines()[-1].strip()
    return tail if len(tail) >= 32 else None


@test()
@soak()
@angreal.command(
    name="fleet",
    about="fleet soak — server + N agents under sustained load (roster/outbox/drift)",
    when_to_use=[
        "validating the execution-agent fleet under sustained load",
        "hunting roster leaks, stuck outbox entries, reconciliation drift",
    ],
    when_not_to_use=["unit testing", "quick validation", "environments without Docker"],
)
def fleet():
    """Run the execution-agent fleet soak."""
    print_section_header("Execution-Agent Fleet Soak")
    print(
        f"  config: duration={DURATION_S}s agents={AGENTS} concurrency={CONCURRENCY} "
        f"sleep={SLEEP_SECONDS}s target_inflight={TARGET_INFLIGHT}"
    )

    print_section_header("Build server + compiler + cloacinactl + agent")
    for pkg in ("cloacina-server", "cloacina-compiler", "cloacinactl", "cloacina-agent"):
        subprocess.run(["cargo", "build", "-p", pkg], cwd=REPO_ROOT, check=True)

    with run_database("fleet-soak") as database:
        _fleet_soak(database.url)


def _fleet_soak(db_url: str):
    """Load a server, a compiler and the agents on `db_url`, and check that
    the fleet stays stable."""
    _assert_ports_free(18088, 19008)
    bootstrap_key = "soak-fleet-key"
    server_bind = "127.0.0.1:18088"
    compiler_bind = "127.0.0.1:19008"
    server_url = f"http://{server_bind}"
    compiler_url = f"http://{compiler_bind}"
    metrics_url = f"{server_url}/metrics"

    home = Path(tempfile.mkdtemp(prefix="fleet-soak-"))
    print(f"  soak home: {home}")

    server_proc = None
    compiler_proc = None
    agent_procs: list[subprocess.Popen] = []

    def _dump(label, path):
        try:
            print(f"--- {label} (tail) ---\n{Path(path).read_text()[-4000:]}\n--- end ---")
        except Exception as exc:
            print(f"(failed to read {path}: {exc})")

    try:
        # --- server (all tasks dispatched to the fleet) --------------------
        print_section_header("Boot server + compiler + agents")
        server_env = os.environ.copy()
        # CLOACINA-T-0640: single server-level executor knob (no glob routing).
        server_env["CLOACINA_DEFAULT_EXECUTOR"] = "fleet"
        server_proc = subprocess.Popen(
            ["target/debug/cloacina-server", "--home", str(home),
             "--database-url", db_url, "--bind", server_bind,
             "--bootstrap-key", bootstrap_key],
            cwd=REPO_ROOT, stdout=open(home / "server.log", "w"),  # noqa: SIM115 - stays open for the subprocess
            stderr=subprocess.STDOUT, env=server_env,
        )
        _wait_http(f"{server_url}/health", "server", proc=server_proc)

        # --- compiler ------------------------------------------------------
        shared_target = REPO_ROOT / "target" / "compiler-e2e-cache"
        shared_target.mkdir(parents=True, exist_ok=True)
        compiler_proc = subprocess.Popen(
            ["target/debug/cloacina-compiler", "--home", str(home),
             "--database-url", db_url, "--bind", compiler_bind,
             "--poll-interval-ms", "500", "--cargo-target-dir", str(shared_target),
             "--cargo-flags-replace=build", "--cargo-flags-replace=--lib"],
            cwd=REPO_ROOT, stdout=open(home / "compiler.log", "w"),  # noqa: SIM115 - stays open for the subprocess
            stderr=subprocess.STDOUT,
        )
        _wait_http(f"{compiler_url}/health", "compiler", timeout_s=60.0, proc=compiler_proc)

        _cloacinactl(home, "config", "profile", "set", "local", server_url,
                     "--api-key", bootstrap_key, "--default")
        _cloacinactl(home, "config", "set", "compiler.local_addr", compiler_bind)

        # --- compile the workflow ------------------------------------------
        print("  compiling fixture (cold build can take minutes; cached <30s)")
        pkg_id = _upload(home, _stage_fixture(home, FIXTURE_SRC))
        body = _poll_build_status(home, pkg_id, {"success"}, timeout_s=900.0)
        assert body.get("build_status") == "success", body
        print("  ok: workflow compiled")

        # --- start N agents ------------------------------------------------
        # CLOACINA-T-1017: an agent takes its tenant from its key, and dispatch
        # only picks an agent of the task's tenant, so mint a key scoped to
        # the tenant of the workload. The key has the role `agent`
        # (CLOACINA-T-1055): no other role may register an agent.
        key_req = urllib.request.Request(
            f"{server_url}/v1/tenants/public/keys",
            data=json.dumps({"name": "soak-fleet-agent", "role": "agent"}).encode(),
            headers={"Authorization": f"Bearer {bootstrap_key}",
                     "Content-Type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(key_req, timeout=10) as resp:
            agent_key = json.loads(resp.read())["key"]
        for i in range(AGENTS):
            # The agent refuses a key on its command line (CLOACINA-T-1256).
            p = subprocess.Popen(
                ["target/debug/cloacina-agent", "--server", server_url,
                 "--max-concurrency", str(CONCURRENCY)],
                cwd=REPO_ROOT, stdout=open(home / f"agent-{i}.log", "w"),  # noqa: SIM115 - stays open for the subprocess
                stderr=subprocess.STDOUT,
                env={**os.environ, "CLOACINA_API_KEY": agent_key},
            )
            agent_procs.append(p)
        time.sleep(4.0)
        for i, p in enumerate(agent_procs):
            if p.poll() is not None:
                _dump(f"agent-{i}.log", home / f"agent-{i}.log")
                raise AssertionError(f"agent {i} exited early: code={p.returncode}")
        print(f"  ok: {AGENTS} agents registered")

        # --- warm-up: prove the fleet path works before loading it ---------
        warm = _poll_run_workflow(home, WORKFLOW_NAME, timeout_s=120.0)
        if _poll_execution_status(home, warm, {"Completed", "Failed", "Cancelled"},
                                  timeout_s=60.0) != "Completed":
            _dump("server.log", home / "server.log")
            raise AssertionError("warm-up execution did not Complete")
        if "agent reported result" not in Path(home / "server.log").read_text():
            raise AssertionError("warm-up did not run on the fleet (no agent report)")
        print("  ok: warm-up executed on the fleet")

        # --- sustained load: closed loop holding ~TARGET_INFLIGHT outstanding
        # so the fleet stays saturated for the whole run. `outstanding` is
        # submitted-minus-completed; we refresh `completed` from /metrics every
        # 2s and submit whenever we're below target. Each task sleeps
        # SLEEP_SECONDS, so work genuinely overlaps (active_workflows > 0).
        print_section_header(
            f"Sustained load for {DURATION_S}s "
            f"(slow task ~{SLEEP_SECONDS}s, target in-flight {TARGET_INFLIGHT})"
        )
        ctx_file = home / "soak-context.json"
        ctx_file.write_text(f'{{"sleep_seconds": {SLEEP_SECONDS}}}')
        completed_before = _metric(_scrape(metrics_url), "cloacina_workflows_total",
                                   'status="completed"')
        submitted = 0
        failed_submits = 0
        completed = 0.0
        max_outbox = 0.0
        max_active = 0.0
        deadline = time.time() + DURATION_S
        last_sample = 0.0
        last_print = 0.0
        while time.time() < deadline:
            now = time.time()
            if now - last_sample >= 2:
                text = _scrape(metrics_url)
                completed = (_metric(text, "cloacina_workflows_total", 'status="completed"')
                             - completed_before)
                outbox = _metric(text, "cloacina_delivery_outbox_open")
                active_w = _metric(text, "cloacina_active_workflows")
                evicted = _metric(text, "cloacina_fleet_agents_evicted_total")
                reassigned = _metric(text, "cloacina_fleet_work_reassigned_total")
                max_outbox = max(max_outbox, outbox)
                max_active = max(max_active, active_w)
                last_sample = now
                if now - last_print >= 10:
                    print(f"  [{int(deadline - now)}s left] submitted={submitted} "
                          f"completed={completed:.0f} in_flight~{submitted - completed:.0f} "
                          f"outbox={outbox:.0f} active_wf={active_w:.0f} "
                          f"evicted={evicted:.0f} reassigned={reassigned:.0f}")
                    last_print = now
            if (submitted - completed) < TARGET_INFLIGHT:
                if _run_once(home, str(ctx_file)):
                    submitted += 1
                else:
                    failed_submits += 1
            else:
                time.sleep(0.05)  # fleet saturated — back off briefly
        print(f"  submitted {submitted} executions ({failed_submits} submit failures)")

        # --- drain: wait for in-flight work to settle ----------------------
        print_section_header("Drain")
        drain_deadline = time.time() + 120
        while time.time() < drain_deadline:
            text = _scrape(metrics_url)
            active_t = _metric(text, "cloacina_active_tasks")
            active_w = _metric(text, "cloacina_active_workflows")
            outbox = _metric(text, "cloacina_delivery_outbox_open")
            if active_t == 0 and active_w == 0 and outbox == 0:
                break
            time.sleep(2)
        text = _scrape(metrics_url)

        # --- stability assertions ------------------------------------------
        print_section_header("Stability checks")
        problems = []
        active_t = _metric(text, "cloacina_active_tasks")
        active_w = _metric(text, "cloacina_active_workflows")
        outbox = _metric(text, "cloacina_delivery_outbox_open")
        evicted = _metric(text, "cloacina_fleet_agents_evicted_total")
        reassigned = _metric(text, "cloacina_fleet_work_reassigned_total")
        completed_after = _metric(text, "cloacina_workflows_total", 'status="completed"')
        failed_after = _metric(text, "cloacina_workflows_total", 'status="failed"')
        completed_delta = completed_after - completed_before

        if active_t != 0 or active_w != 0:
            problems.append(f"stuck in-flight after drain: active_tasks={active_t:.0f} "
                            f"active_workflows={active_w:.0f}")
        if outbox != 0:
            problems.append(f"outbox did not drain: cloacina_delivery_outbox_open={outbox:.0f}")
        if evicted != 0:
            problems.append(f"roster drift: cloacina_fleet_agents_evicted_total={evicted:.0f} "
                            "(agents were declared dead under load)")
        if reassigned != 0:
            problems.append(f"spurious reclaim: cloacina_fleet_work_reassigned_total={reassigned:.0f}")
        if completed_delta < submitted:
            problems.append(f"lost work: completed +{completed_delta:.0f} but submitted "
                            f"{submitted} during the soak")
        if failed_after != 0:
            problems.append(f"workflow failures: cloacina_workflows_total{{status=failed}}={failed_after:.0f}")
        dead_agents = [i for i, p in enumerate(agent_procs) if p.poll() is not None]
        if dead_agents:
            problems.append(f"agent process(es) exited during soak: {dead_agents}")
        # The soak is only meaningful if the fleet was actually under sustained
        # concurrent load. With slow tasks + closed-loop submission,
        # active_workflows should reach roughly full slot capacity.
        load_floor = AGENTS * CONCURRENCY
        if max_active < load_floor:
            problems.append(f"fleet never loaded: peak active_workflows {max_active:.0f} "
                            f"< {load_floor} (agents × concurrency) — workload too light or "
                            "submission couldn't keep the fleet busy")

        print(f"  submitted={submitted} completed_delta={completed_delta:.0f} "
              f"peak_active_wf={max_active:.0f} (floor {load_floor}) "
              f"max_outbox={max_outbox:.0f} evicted={evicted:.0f} reassigned={reassigned:.0f}")

        if problems:
            _dump("server.log", home / "server.log")
            raise AssertionError("fleet soak instability:\n  - " + "\n  - ".join(problems))

        print_final_success(
            f"Fleet soak stable over {DURATION_S}s: {submitted} executions completed "
            f"under sustained load (peak {max_active:.0f} in-flight), outbox bounded "
            f"(max {max_outbox:.0f}), no evictions, no lost work."
        )
    finally:
        for p in agent_procs:
            _kill(p)
        _kill(compiler_proc)
        _kill(server_proc)
        print(f"  (logs preserved in {home})")
