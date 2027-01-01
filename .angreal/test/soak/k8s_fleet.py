# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.

"""Kubernetes fleet-actuator SOAK — the long-running control-plane stability
test we actually care about (k8s, not Docker) (CLOACINA-T-0816, COLLIERY-I-0126).

Where `soak fleet-actuator` soaks the *Docker* actuator, THIS soaks the
**Kubernetes** actuator under the chart's REAL RBAC: it stands up the same k3s
e2e platform as `e2e k8s-fleet` (k3s + registry + a helm-installed
cloacina-server bound to the fleet ServiceAccount, `fleet.actuator=kubernetes`),
seeds 2-3 tenants, and then for `--duration` seconds (default 24h) drives:

- a STEADY load: two tenants are provisioned once and held — their agent
  Deployments stay at desired replicas, their pods register + heartbeat, and
  the leader-gated reconcile loop runs continuously. A loaded, healthy fleet
  that gets falsely evicted is the #1 thing this hunts.
- periodic CHURN: a scratch tenant is scaled up/down on `--snapshot`-cadence so
  the K8s actuator continuously creates/patches/scales Deployments + Secrets
  (the real RBAC path), giving the reconcile + namespace lifecycle a sustained
  workout.

Every `--snapshot-interval` (default 60s) it APPENDS one JSON line to a DURABLE,
tailable log under `.angreal/test/soak/runs/` (a path that survives
`angreal purge` / `target` cleaning) capturing: server `/ready`, per-tenant
`GET /v1/agents` counts, kubectl counts (tenant namespaces, Deployment
spec/ready replicas, Secrets, pods by phase), `cloacina_fleet_agents_evicted_total`
+ `cloacina_fleet_work_reassigned_total`, the `api_keys` row count, the
leader/advisory-lock holder, and the **Docker VM disk free %**. The file is
flushed each snapshot so a crash / disk-full is captured WITH its cause.

VERDICT (computed continuously for abort + once at the end, written as a final
SUMMARY block to the log):
- steady fleets' per-tenant `actual_count` never spuriously dropped below
  `desired_count` after convergence (no eviction drift),
- convergence held — managed Deployment replicas ≈ sum(desired_count) and NO
  orphaned namespaces / Deployments / Secrets accumulate across churn cycles,
- `api_keys` growth quantified + bounded (keys-per-spawn),
- `/ready` failure count == 0,
- reconcile / leader-loop error count == 0 (server log scrape),
- no pods stuck CrashLoopBackOff / Pending.

DISK-SAFETY (critical for a 24h unattended run): every snapshot checks the
Docker VM disk free %; if it falls below `--disk-floor` (default 12%) the soak
ABORTS GRACEFULLY — scales every tenant to 0, reaps the managed namespaces,
logs `ABORT: disk-pressure` with the last-good state, tears the platform down
to reclaim space, and exits non-zero — rather than crash-filling the machine.
SIGTERM/SIGINT do the same graceful scale-to-0 + teardown.

Run with:
  angreal test soak k8s-fleet --duration 120              # SHORT validation
  angreal test soak k8s-fleet                              # 24h (default)
  angreal test soak k8s-fleet --reuse-cluster              # attach to a live platform
  angreal test soak k8s-fleet --no-teardown                # leave platform up at end

Tunable via env (flags override):
  CLOACINA_SOAK_K8S_DURATION_S    soak seconds (86400 = 24h)
  CLOACINA_SOAK_K8S_STEADY        agents per steady tenant (2)
  CLOACINA_SOAK_K8S_CHURN         churn-tenant amplitude (2)
  CLOACINA_SOAK_K8S_DISK_FLOOR    disk-free abort threshold, percent (12)
"""

import contextlib
import json
import os
import shutil
import signal
import subprocess
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path

import angreal  # type: ignore
from harness.api import Api, status_of
from harness.fleet_api import fleet_counts, set_desired
from harness.k3s import (
    COMPOSE_FILE,
    bring_up_cluster,
    helm_deploy_server,
    k3s_compose,
    kube_env,
    kubectl,
    kubectl_json,
    prepare_images,
    server_logs,
    server_values,
    start_port_forward,
)
from harness.metrics import metric, scrape
from harness.output import flush_each_line, print_final_success, print_section_header
from harness.processes import require_tool, stop_process
from harness.steps import run_steps
from harness.waits import wait_http

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
soak = angreal.command_group(name="soak", about="sustained-load soak tests")

# --- stable platform identity so --reuse-cluster can re-attach ---------------
# A FIXED compose project + host kubeconfig dir (the e2e uses a random project +
# temp dir per run; the soak owns a single long-lived platform instead). The
# platform dir lives under .angreal/ so it survives `angreal purge` / target
# cleaning. It holds the kubeconfig + the rendered helm values.
PROJECT = "cloacina-k8s-soak"
RELEASE = "fleet-e2e"
NS = "cloacina-fleet-e2e"
BOOTSTRAP_KEY = "k8s-fleet-e2e-bootstrap-key"
PLATFORM_DIR = Path(__file__).resolve().parent / ".k8s-platform"
KUBECONFIG = PLATFORM_DIR / "kubeconfig.host.yaml"
RUNS_DIR = Path(__file__).resolve().parent / "runs"

# Distinct from the e2e port-forward (18092) so a stray e2e forward can't clash.
FWD_PORT = 18094
# The chart serves /metrics on its own port and Service (CLOACINA-T-1032), so
# the soak forwards that Service too.
METRICS_FWD_PORT = 18095
TAG = "k8s-soak"

# Advisory-lock key the fleet control loop leader-elects on
# (crates/cloacina-server-fleet/src/autoscaler/leader.rs::FLEET_CONTROL_LOCK_KEY).
FLEET_LOCK_KEY = 8110127

# Tenants (namespaces become cloacina-tenant-<name>). 2 steady + 1 churn = 3.
STEADY_TENANTS = ["soaksteadya", "soaksteadyb"]
CHURN_TENANT = "soakchurn"
ALL_TENANTS = STEADY_TENANTS + [CHURN_TENANT]

DURATION_S = int(os.environ.get("CLOACINA_SOAK_K8S_DURATION_S", "86400"))
STEADY = int(os.environ.get("CLOACINA_SOAK_K8S_STEADY", "2"))
CHURN = int(os.environ.get("CLOACINA_SOAK_K8S_CHURN", "2"))
DISK_FLOOR = float(os.environ.get("CLOACINA_SOAK_K8S_DISK_FLOOR", "12"))

POSTGRES_DEPLOY = f"deploy/{RELEASE}-postgresql"
SERVER_DEPLOY = f"deploy/{RELEASE}-cloacina-server"


# ---------------------------------------------------------------------------
# REST helpers (fleet provision/deprovision + roster) — base URL bound per run
# ---------------------------------------------------------------------------

def _api(base):
    return Api(base, BOOTSTRAP_KEY)


def _ensure_tenant(base, tenant):
    """Create a tenant (idempotent) + lift its agent limit so we can provision."""
    _api(base).request("POST", "/v1/tenants", {"name": tenant}, expect=None)
    _api(base).request("POST", f"/v1/tenants/{tenant}/limits", {"max_agents": STEADY + CHURN + 5}, expect=None)
    code, _ = _api(base).request("GET", f"/v1/tenants/{tenant}/fleet", expect=None)
    if code != 200:
        raise RuntimeError(f"tenant {tenant} not usable after create (GET fleet -> {code})")


def _roster_by_tenant(base):
    code, roster = _api(base).request("GET", "/v1/agents", expect=None)
    counts = {}
    if code == 200 and isinstance(roster, dict):
        for a in roster.get("items", []):
            t = a.get("tenant_id")
            counts[t] = counts.get(t, 0) + 1
    return counts


# ---------------------------------------------------------------------------
# kubectl / psql / disk probes
# ---------------------------------------------------------------------------

def _tenant_ns(tenant):
    return f"cloacina-tenant-{tenant}"


def _tenant_namespaces():
    """All actuator-created tenant namespaces (cloacina-tenant-*)."""
    data = kubectl_json(["get", "ns"], KUBECONFIG)
    if not data:
        return []
    return [i["metadata"]["name"] for i in data.get("items", [])
            if i["metadata"]["name"].startswith("cloacina-tenant-")]


def _tenant_k8s(tenant):
    """Deployment replicas (spec/ready), secret count, pods-by-phase for a tenant
    namespace. Returns a dict; zeros if the namespace doesn't exist yet."""
    ns = _tenant_ns(tenant)
    out = {"deploy_spec": 0, "deploy_ready": 0, "deployments": 0,
           "secrets": 0, "pods": {"Running": 0, "Pending": 0,
                                  "CrashLoopBackOff": 0, "other": 0}}
    deploys = kubectl_json(["get", "deploy", "-n", ns], KUBECONFIG)
    if deploys:
        items = deploys.get("items", [])
        out["deployments"] = len(items)
        for d in items:
            out["deploy_spec"] += d.get("spec", {}).get("replicas", 0) or 0
            out["deploy_ready"] += d.get("status", {}).get("readyReplicas", 0) or 0
    # The actuator's per-tenant Secret is named `cloacina-agent-key` and is NOT
    # labelled app.kubernetes.io/name=cloacina-agent, so count actuator secrets
    # by name (any extra cloacina-agent-key* secret => orphaned managed object).
    secrets = kubectl_json(["get", "secret", "-n", ns], KUBECONFIG)
    if secrets:
        out["secrets"] = sum(1 for s in secrets.get("items", [])
                             if s["metadata"]["name"].startswith("cloacina-agent-key"))
    pods = kubectl_json(["get", "pods", "-n", ns,
                          "-l", "app.kubernetes.io/name=cloacina-agent"], KUBECONFIG)
    if pods:
        for p in pods.get("items", []):
            phase = p.get("status", {}).get("phase", "other")
            # surface CrashLoopBackOff from container statuses (phase stays Running)
            crash = False
            for cs in p.get("status", {}).get("containerStatuses", []) or []:
                waiting = (cs.get("state", {}).get("waiting") or {})
                if waiting.get("reason") == "CrashLoopBackOff":
                    crash = True
            if crash:
                out["pods"]["CrashLoopBackOff"] += 1
            elif phase in out["pods"]:
                out["pods"][phase] += 1
            else:
                out["pods"]["other"] += 1
    return out


def _psql(sql):
    """Run a scalar query against the in-cluster postgres; '' on failure."""
    r = subprocess.run(
        ["kubectl", "exec", POSTGRES_DEPLOY, "-n", NS, "--",
         "env", "PGPASSWORD=cloacina", "psql", "-U", "cloacina", "-d", "cloacina",
         "-tAc", sql],
        env=kube_env(KUBECONFIG), capture_output=True, text=True, check=False,
    )
    return (r.stdout or "").strip()


def _api_key_count():
    try:
        return int(_psql("SELECT count(*) FROM cloacina_global.api_keys") or "0")
    except ValueError:
        return -1


def _leader_holder():
    """Best-effort leader/advisory-lock holder.

    The fleet control loop takes a *session-level* advisory lock per tick and
    releases it, so pg_locks is usually empty between ticks; the running
    single-replica server pod IS the de-facto leader. Report both: the holder
    pid (when a tick is mid-flight) and the server pod name."""
    holder = _psql(
        f"SELECT a.application_name||':'||a.pid FROM pg_locks l "
        f"JOIN pg_stat_activity a ON l.pid=a.pid "
        f"WHERE l.locktype='advisory' AND l.objid={FLEET_LOCK_KEY} LIMIT 1")
    pod = subprocess.run(
        ["kubectl", "get", "pods", "-n", NS, "-l",
         "app.kubernetes.io/name=cloacina-server",
         "-o", "jsonpath={.items[0].metadata.name}"],
        env=kube_env(KUBECONFIG), capture_output=True, text=True, check=False,
    ).stdout.strip()
    return {"server_pod": pod or "?", "advisory_holder": holder or None}


def _disk_free_pct():
    """Docker VM disk free %, probed via a throwaway alpine container.

    Returns free-percent as a float, or -1.0 if the probe fails (treated as a
    non-abort 'unknown' so a flaky probe never crash-aborts a 24h run)."""
    r = subprocess.run(
        ["docker", "run", "--rm", "alpine", "sh", "-c", "df -P / | tail -1"],
        capture_output=True, text=True, check=False, timeout=30,
    )
    try:
        # filesystem size used avail use% mount  ->  use% is the 5th field
        use_pct = int(r.stdout.split()[4].rstrip("%"))
        return float(100 - use_pct)
    except (IndexError, ValueError):
        return -1.0


# ---------------------------------------------------------------------------
# durable log
# ---------------------------------------------------------------------------

def _now_iso():
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


class DurableLog:
    """Append-and-flush JSON-line log. Every write hits disk so a crash /
    disk-full leaves the cause on durable storage."""

    def __init__(self, path):
        self.path = path
        self._f = open(path, "a", buffering=1)  # noqa: SIM115 - line-buffered

    def write(self, obj):
        self._f.write(json.dumps(obj, separators=(",", ":")) + "\n")
        self._f.flush()
        os.fsync(self._f.fileno())

    def close(self):
        with contextlib.suppress(Exception):
            self._f.close()


# ---------------------------------------------------------------------------
# graceful scale-to-0 + reap
# ---------------------------------------------------------------------------

def _scale_all_to_zero(base):
    """Drive every soak tenant's desired_count to 0 (best effort)."""
    for t in ALL_TENANTS:
        try:
            set_desired(_api(base), t, 0)
        except Exception as exc:
            print(f"  (scale-to-0 {t}: {exc})")


def _reap_tenant_namespaces():
    """Delete the actuator-managed tenant namespaces (reaps deploys/secrets/pods)."""
    for ns in _tenant_namespaces():
        kubectl(["delete", "namespace", ns, "--wait=false"], KUBECONFIG, check=False)


@dataclass
class SoakLane:
    """What the steps of the soak share."""

    log: DurableLog
    duration_s: int
    snapshot_s: int
    disk_floor: float
    reuse_cluster: bool
    skip_build: bool
    # Why the soak stops early: a signal or the disk. The load loop and the
    # verdict read it.
    abort_reason: str | None = None
    # The tear down removes the platform even with `--no-teardown`.
    force_teardown: bool = False
    aborted: bool = False

    # The port-forwards of the server and of its metrics Service.
    forwards: list = field(default_factory=list)
    base: str | None = None
    metrics_base: str = ""

    # The values before the load.
    evicted0: float = 0.0
    reassigned0: float = 0.0
    keys0: int = 0

    # What the load loop counted.
    snapshots: int = 0
    ready_failures: int = 0
    # Samples where a steady tenant has fewer agents than it asks for.
    drift_samples: int = 0
    worst_drift: list = field(default_factory=list)
    crashloop_samples: int = 0
    # The agents that the churn asked for.
    spawn_ops: int = 0
    churn_high: bool = False

    def fleet(self, tenant: str) -> tuple:
        """The desired and the actual agents of a tenant."""
        return fleet_counts(_api(self.base), tenant)

    def scale(self, tenant: str, desired: int) -> int:
        """Set the desired agents of a tenant."""
        return set_desired(_api(self.base), tenant, desired)

    def fleet_metrics(self) -> tuple[float, float]:
        """The evicted agents and the reassigned work, from `/metrics`."""
        text = scrape(f"{self.metrics_base}/metrics")
        return (
            metric(text, "cloacina_fleet_agents_evicted_total"),
            metric(text, "cloacina_fleet_work_reassigned_total"),
        )


@contextmanager
def _platform(lane: SoakLane, no_teardown: bool) -> Iterator[SoakLane]:
    """k3s, a registry and the server from the chart, with its real RBAC. The
    tear down scales each tenant to 0, and removes the platform."""
    # SIGTERM/SIGINT -> graceful abort.
    def _on_signal(signum, _frame):
        lane.abort_reason = f"signal-{signal.Signals(signum).name}"
        print(f"\n  !! {lane.abort_reason} received — aborting gracefully")
    try:
        signal.signal(signal.SIGINT, _on_signal)
        signal.signal(signal.SIGTERM, _on_signal)
    except ValueError:
        # not the main thread (unusual invocation) — fall back to KeyboardInterrupt
        print("  (signal handlers unavailable off main thread; SIGINT still aborts)")

    compose_env = os.environ.copy()
    compose_env["CLOACINA_K8S_E2E_HOSTDIR"] = str(PLATFORM_DIR)
    try:
        print_section_header("Platform (k3s + registry + server, real RBAC)")
        bring_up_cluster(PROJECT, PLATFORM_DIR, compose_env, KUBECONFIG, reuse=lane.reuse_cluster)
        _server_ref, agent_ref = prepare_images(TAG, lane.skip_build or lane.reuse_cluster)
        helm_deploy_server(
            KUBECONFIG, PLATFORM_DIR, server_values(TAG, agent_ref),
            release=RELEASE, ns=NS, bootstrap_key=BOOTSTRAP_KEY, reuse=lane.reuse_cluster,
        )
        yield lane
    except SystemExit:
        raise
    except BaseException as exc:
        lane.log.write({"event": "ERROR", "ts": _now_iso(), "error": repr(exc)})
        raise
    finally:
        # graceful scale-to-0 always (idempotent, protects against leaked agents)
        if lane.base is not None:
            print_section_header("Teardown")
            _scale_all_to_zero(lane.base)
        for forward in lane.forwards:
            stop_process(forward)
        if lane.force_teardown:
            _reap_tenant_namespaces()

        torn_down = lane.force_teardown or not no_teardown
        if torn_down:
            print(f"  tearing down platform (project={PROJECT})"
                  + (" [forced: disk-pressure]" if lane.force_teardown else ""))
            try:
                k3s_compose(["down", "-v"], PROJECT, env=compose_env)
            except Exception as exc:
                print(f"  (compose down error: {exc})")
            shutil.rmtree(PLATFORM_DIR, ignore_errors=True)
        else:
            print(f"  --no-teardown: platform left UP (tenants scaled to 0).\n"
                  f"    KUBECONFIG={KUBECONFIG}\n"
                  f"    kubectl --kubeconfig {KUBECONFIG} get pods -A\n"
                  f"    reuse next run: angreal test soak k8s-fleet --reuse-cluster\n"
                  f"    teardown: docker compose -f {COMPOSE_FILE} -p {PROJECT} down -v "
                  f"&& rm -rf {PLATFORM_DIR}")
        lane.log.write({"event": "end", "ts": _now_iso(), "aborted": lane.aborted, "torn_down": torn_down})
        lane.log.close()
        print(f"  DURABLE LOG: {lane.log.path}")


def server_and_metrics_answer(lane: SoakLane) -> None:
    """The server is ready, and its metrics Service answers, through port-forwards."""
    forward, lane.base = start_port_forward(KUBECONFIG, NS, f"{RELEASE}-cloacina-server", FWD_PORT)
    lane.forwards.append(forward)
    if not wait_http(f"{lane.base}/ready", interval_s=1, request_timeout_s=2, timeout_s=90, proc=forward):
        print(server_logs(KUBECONFIG, RELEASE, NS))
        raise RuntimeError("server /ready never became healthy via port-forward")
    print("  server /ready healthy ✓ (actuator=kubernetes, fleet RBAC)")
    # The chart serves /metrics on a Service of its own.
    forward, lane.metrics_base = start_port_forward(
        KUBECONFIG, NS, f"{RELEASE}-cloacina-server-metrics", METRICS_FWD_PORT, service_port=9090
    )
    lane.forwards.append(forward)
    if not wait_http(f"{lane.metrics_base}/metrics", interval_s=1, request_timeout_s=2, timeout_s=30, proc=forward):
        raise RuntimeError("the metrics Service never answered via port-forward")


def steady_fleets_start(lane: SoakLane) -> None:
    """Make the tenants, and give each steady tenant its agents."""
    for t in ALL_TENANTS:
        _ensure_tenant(lane.base, t)
    for t in STEADY_TENANTS:
        lane.scale(t, STEADY)
    lane.scale(CHURN_TENANT, 0)

    # wait for steady fleets to converge (actual>=desired) before we start
    # counting eviction drift — initial pod spin-up is not drift.
    print("  waiting for steady fleets to converge...")
    conv_deadline = time.time() + 240
    while time.time() < conv_deadline:
        if all((lane.fleet(t)[1] or 0) >= STEADY for t in STEADY_TENANTS):
            break
        time.sleep(5)
    for t in STEADY_TENANTS:
        d, a = lane.fleet(t)
        print(f"    {t}: desired={d} actual={a}")


def baselines(lane: SoakLane) -> None:
    """Write down the counters before the load."""
    lane.evicted0, lane.reassigned0 = lane.fleet_metrics()
    lane.keys0 = _api_key_count()
    lane.log.write({"event": "baseline", "ts": _now_iso(), "evicted": lane.evicted0,
                    "reassigned": lane.reassigned0, "api_keys": lane.keys0})
    print(f"  baseline: evicted={lane.evicted0:.0f} reassigned={lane.reassigned0:.0f} "
          f"api_keys={lane.keys0}")


def _flip_churn(lane: SoakLane) -> None:
    """Give the churn tenant its agents, or take them away."""
    if lane.churn_high:
        lane.scale(CHURN_TENANT, 0)
    else:
        lane.spawn_ops += lane.scale(CHURN_TENANT, CHURN)
    lane.churn_high = not lane.churn_high


def _count_faults(lane: SoakLane, snap: dict) -> None:
    """Add the faults of one snapshot to the counts of the lane."""
    if snap["ready"] != 200:
        lane.ready_failures += 1
    # eviction drift on the STEADY fleets (desired held at STEADY)
    for t in STEADY_TENANTS:
        d, a = snap["fleet"][t].get("desired"), snap["fleet"][t].get("actual")
        if d is not None and a is not None and a < d:
            lane.drift_samples += 1
            if len(lane.worst_drift) < 20:
                lane.worst_drift.append({"tenant": t, "desired": d, "actual": a})
    # CrashLoop across any tenant
    if any(k["pods"]["CrashLoopBackOff"] > 0 for k in snap["k8s"]["tenants"].values()):
        lane.crashloop_samples += 1


def _snapshot(lane: SoakLane, elapsed_s: int) -> dict:
    """One line of the durable log: the state of the server, the fleets, the
    cluster and the disk."""
    ready = status_of(f"{lane.base}/ready")
    roster = _roster_by_tenant(lane.base)
    fleet_state = {t: dict(zip(("desired", "actual"), lane.fleet(t))) for t in ALL_TENANTS}
    k8s = {t: _tenant_k8s(t) for t in ALL_TENANTS}
    tenant_ns = _tenant_namespaces()
    evicted, reassigned = lane.fleet_metrics()
    return {
        "event": "snapshot", "ts": _now_iso(),
        "elapsed_s": elapsed_s, "ready": ready,
        "agents_by_tenant": roster,
        "agents_total": sum(roster.values()),
        "fleet": fleet_state,
        "k8s": {"tenant_namespaces": len(tenant_ns), "tenants": k8s},
        "metrics": {"evicted": evicted, "reassigned": reassigned},
        "api_keys": _api_key_count(),
        "leader": _leader_holder(),
        "disk_free_pct": _disk_free_pct(),
    }


def sustained_load_and_churn(lane: SoakLane) -> None:
    """Hold the steady fleets and flip the churn tenant, with a snapshot each
    time. A full disk or a signal stops the loop."""
    print(f"  for {lane.duration_s}s")
    start = time.time()
    deadline = start + lane.duration_s
    next_snap = start  # snapshot immediately, then every snapshot_s
    while time.time() < deadline and not lane.abort_reason:
        now = time.time()
        if now < next_snap:
            time.sleep(min(1.0, next_snap - now))
            continue
        next_snap = now + lane.snapshot_s

        _flip_churn(lane)
        snap = _snapshot(lane, int(now - start))
        _count_faults(lane, snap)
        lane.log.write(snap)
        lane.snapshots += 1
        disk = snap["disk_free_pct"]
        print(f"  [{int(deadline - now)}s left] ready={snap['ready']} "
              f"agents={snap['agents_total']} ns={snap['k8s']['tenant_namespaces']} "
              f"evicted={snap['metrics']['evicted']:.0f} reassigned={snap['metrics']['reassigned']:.0f} "
              f"keys={snap['api_keys']} disk_free={disk:.0f}% drift={lane.drift_samples}")

        # --- DISK-SAFETY abort ---
        if 0 <= disk < lane.disk_floor:
            lane.abort_reason = "disk-pressure"
            lane.force_teardown = True
            lane.log.write({"event": "ABORT", "ts": _now_iso(), "reason": "disk-pressure",
                            "disk_free_pct": disk, "disk_floor_pct": lane.disk_floor,
                            "last_good": snap})
            print(f"\n  !! ABORT: disk-pressure ({disk:.0f}% < {lane.disk_floor}%) — "
                  f"scaling to 0 + reaping + tearing down to protect the machine")


def churn_settles(lane: SoakLane) -> None:
    """Stop the churn, and wait until the replicas are what each tenant asks for."""
    if lane.abort_reason:
        print(f"  skipped: the soak aborted ({lane.abort_reason})")
        return
    lane.scale(CHURN_TENANT, 0)
    settle_deadline = time.time() + 120
    while time.time() < settle_deadline:
        if all(_tenant_k8s(t)["deploy_spec"] == (lane.fleet(t)[0] or 0) for t in ALL_TENANTS):
            break
        time.sleep(5)


def _final_state(lane: SoakLane) -> dict:
    """The state of the fleets, the cluster and the server log after the load."""
    k8s = {t: _tenant_k8s(t) for t in ALL_TENANTS}
    evicted, reassigned = lane.fleet_metrics()
    keys = _api_key_count()
    key_delta = (keys - lane.keys0) if (keys >= 0 and lane.keys0 >= 0) else None
    # orphan accumulation: a Deployment/Secret count > 1 per namespace means
    # stale managed objects piling up.
    orphans = []
    for t, k in k8s.items():
        if k["deployments"] > 1:
            orphans.append(f"{t}:{k['deployments']} deployments")
        if k["secrets"] > 1:
            orphans.append(f"{t}:{k['secrets']} secrets")
    return {
        "sum_desired": sum((lane.fleet(t)[0] or 0) for t in ALL_TENANTS),
        "sum_replicas": sum(k["deploy_spec"] for k in k8s.values()),
        "tenant_namespaces": len(_tenant_namespaces()),
        "orphans": orphans,
        # pods stuck Pending at the end (post-settle Pending is a real problem)
        "stuck_pending": [t for t, k in k8s.items() if k["pods"]["Pending"] > 0],
        "evicted": evicted,
        "reassigned": reassigned,
        "keys": keys,
        "key_delta": key_delta,
        "keys_per_spawn": (key_delta / lane.spawn_ops) if (key_delta is not None and lane.spawn_ops) else None,
        "log_errors": [ln for ln in server_logs(KUBECONFIG, RELEASE, NS, tail=4000).splitlines()
                       if ("tenant reconcile failed" in ln
                           or "is forbidden" in ln
                           or "fleet leadership" in ln and "failed" in ln
                           or (" ERROR " in ln and "fleet" in ln.lower()))],
    }


def _problems(lane: SoakLane, end: dict) -> list[str]:
    """Each reason to fail the soak, from the counts of the load and `end`."""
    problems = []
    if lane.drift_samples > 0:
        problems.append(f"eviction drift: steady fleet actual<desired in "
                        f"{lane.drift_samples} sample(s) — a loaded healthy agent was lost")
    if abs(end["sum_replicas"] - end["sum_desired"]) > 1:
        problems.append(f"non-convergence: {end['sum_replicas']} managed replicas vs "
                        f"{end['sum_desired']} sum(desired_count)")
    # we churn ONE scratch tenant, so the namespace set should never exceed the
    # tenants we control
    if end["tenant_namespaces"] > len(ALL_TENANTS):
        problems.append(f"orphaned namespaces accumulated: {end['tenant_namespaces']} "
                        f"cloacina-tenant-* ns > {len(ALL_TENANTS)} controlled tenants")
    if end["orphans"]:
        problems.append("orphaned managed objects: " + ", ".join(end["orphans"]))
    if lane.ready_failures > 0:
        problems.append(f"/ready unhealthy in {lane.ready_failures} sample(s)")
    if end["reassigned"] - lane.reassigned0 != 0:
        problems.append(f"work reassigned: +{end['reassigned'] - lane.reassigned0:.0f}")
    if end["log_errors"]:
        problems.append(f"reconcile/leader-loop errors in server log "
                        f"({len(end['log_errors'])}); first: {end['log_errors'][0][:200]}")
    if lane.crashloop_samples > 0:
        problems.append(f"pods CrashLoopBackOff in {lane.crashloop_samples} sample(s)")
    if end["stuck_pending"]:
        problems.append(f"pods stuck Pending after settle: {end['stuck_pending']}")
    if end["keys_per_spawn"] is not None and end["keys_per_spawn"] > 3.0:
        problems.append(f"pathological key growth: {end['key_delta']} keys / ~{lane.spawn_ops} "
                        f"spawns ({end['keys_per_spawn']:.1f}/spawn)")
    return problems


def verdict(lane: SoakLane) -> None:
    """Write the SUMMARY line, and fail when the soak aborted or found a problem."""
    end = _final_state(lane)
    problems = _problems(lane, end)
    per_spawn = end["keys_per_spawn"]
    lane.log.write({
        "event": "SUMMARY", "ts": _now_iso(),
        "aborted": bool(lane.abort_reason), "abort_reason": lane.abort_reason,
        "duration_s": lane.duration_s, "snapshots": lane.snapshots,
        "steady_eviction_drift_samples": lane.drift_samples,
        "worst_drift": lane.worst_drift,
        "convergence": {"managed_replicas": end["sum_replicas"], "sum_desired": end["sum_desired"]},
        "tenant_namespaces": end["tenant_namespaces"], "controlled_tenants": len(ALL_TENANTS),
        "orphan_objects": end["orphans"],
        "ready_failures": lane.ready_failures,
        "evicted": {"start": lane.evicted0, "end": end["evicted"], "delta": end["evicted"] - lane.evicted0},
        "reassigned": {"start": lane.reassigned0, "end": end["reassigned"],
                       "delta": end["reassigned"] - lane.reassigned0},
        "api_keys": {"start": lane.keys0, "end": end["keys"], "delta": end["key_delta"],
                     "spawn_ops": lane.spawn_ops, "per_spawn": per_spawn},
        "crashloop_samples": lane.crashloop_samples, "stuck_pending": end["stuck_pending"],
        "reconcile_leader_errors": len(end["log_errors"]),
        "problems": problems,
        "verdict": "FAIL" if (problems or lane.abort_reason) else "PASS",
    })

    print(f"  snapshots={lane.snapshots} drift={lane.drift_samples} "
          f"convergence(managed={end['sum_replicas']}==desired={end['sum_desired']}) "
          f"ns={end['tenant_namespaces']}/{len(ALL_TENANTS)} ready_fail={lane.ready_failures}")
    print(f"  evicted {lane.evicted0:.0f}->{end['evicted']:.0f} (churn raises this — informational) "
          f"reassigned delta={end['reassigned'] - lane.reassigned0:.0f}")
    print(f"  api_keys {lane.keys0}->{end['keys']} (delta {end['key_delta']}, ~{per_spawn}"
          f"{'' if per_spawn is None else '/spawn'} over {lane.spawn_ops} spawns)")
    print(f"  reconcile/leader errors={len(end['log_errors'])} crashloop={lane.crashloop_samples} "
          f"stuck_pending={end['stuck_pending']}")

    if lane.abort_reason:
        lane.aborted = True
        raise SystemExit(
            f"SOAK ABORTED ({lane.abort_reason}). Summary + last-good state in {lane.log.path}")
    if problems:
        raise AssertionError(
            "K8s fleet-actuator soak instability:\n  - " + "\n  - ".join(problems))
    print(f"  the actuator converged (managed={end['sum_replicas']}==desired={end['sum_desired']}), no eviction "
          f"drift on the steady fleets, no work reassignment, /ready healthy, no orphaned ns/objects; "
          f"key growth ~{per_spawn}/spawn")


STEPS = (
    server_and_metrics_answer,
    steady_fleets_start,
    baselines,
    sustained_load_and_churn,
    churn_settles,
    verdict,
)


@test()
@soak()
@angreal.command(
    name="k8s-fleet",
    about="K8s fleet-actuator SOAK — sustained load + churn under real chart RBAC (CLOACI-T-0816)",
    when_to_use=[
        "long-running (24h) stability soak of the Kubernetes fleet actuator",
        "hunting eviction drift, non-convergence, orphaned namespaces/secrets, key leaks under churn",
    ],
    when_not_to_use=[
        "the quick e2e correctness check (use `e2e k8s-fleet`)",
        "the Docker actuator soak (use `soak fleet-actuator`)",
        "environments without docker/kubectl/helm",
    ],
    tool=angreal.ToolDescription(
        "Starts a k3s cluster in Docker with the compose project `cloacina-k8s-soak`. Each run on this "
        "machine uses that project. At the end it removes the containers and the volumes of the project. "
        "With `--no-teardown` or `--reuse-cluster` they stay. Do not start it while a second session runs it.",
        risk_level="destructive",
    ),
)
@angreal.argument(name="duration", long="duration", required=False, takes_value=True,
                  is_flag=False, help="soak seconds (default 86400 = 24h; use 120 for validation)")
@angreal.argument(name="snapshot_interval", long="snapshot-interval", required=False,
                  takes_value=True, is_flag=False,
                  help="seconds between durable snapshots + churn flips (default 60)")
@angreal.argument(name="reuse_cluster", long="reuse-cluster", takes_value=False, is_flag=True,
                  help="attach to an already-running soak platform (skip rebuild/redeploy)")
@angreal.argument(name="no_teardown", long="no-teardown", takes_value=False, is_flag=True,
                  help="leave the platform up at the end (managed pods scaled to 0)")
@angreal.argument(name="disk_floor", long="disk-floor", required=False, takes_value=True,
                  is_flag=False, help="abort when Docker VM disk free %% drops below this (default 12)")
@angreal.argument(name="skip_build", long="skip-build", takes_value=False, is_flag=True,
                  help="reuse already-built server/agent images (no docker build)")
def k8s_fleet(duration=None, snapshot_interval=None, reuse_cluster=False,
              no_teardown=False, disk_floor=None, skip_build=False):
    # A 24h run redirected to a file is live-tailable; the DURABLE LOG is still
    # the fsync'd source of truth.
    flush_each_line()

    require_tool("docker", "install Docker Desktop or colima")
    require_tool("kubectl", "sudo port install kubectl")
    require_tool("helm", "sudo port install kubernetes-helm")

    PLATFORM_DIR.mkdir(parents=True, exist_ok=True)
    RUNS_DIR.mkdir(parents=True, exist_ok=True)
    ts = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    lane = SoakLane(
        log=DurableLog(RUNS_DIR / f"k8s-soak-{ts}.log"),
        duration_s=int(duration) if duration else DURATION_S,
        snapshot_s=int(snapshot_interval) if snapshot_interval else 60,
        disk_floor=float(disk_floor) if disk_floor else DISK_FLOOR,
        reuse_cluster=bool(reuse_cluster),
        skip_build=bool(skip_build),
    )

    print_section_header("Kubernetes Fleet-Actuator SOAK (real chart RBAC)")
    print(f"  duration={lane.duration_s}s ({lane.duration_s / 3600:.2f}h)  snapshot={lane.snapshot_s}s  "
          f"disk-floor={lane.disk_floor}%")
    print(f"  steady tenants={STEADY_TENANTS} @ {STEADY} agents each; churn={CHURN_TENANT} ±{CHURN}")
    print(f"  DURABLE LOG: {lane.log.path}")
    print(f"  platform: project={PROJECT} kubeconfig={KUBECONFIG} reuse={lane.reuse_cluster}")
    lane.log.write({"event": "start", "ts": _now_iso(), "duration_s": lane.duration_s,
                    "snapshot_interval_s": lane.snapshot_s, "disk_floor_pct": lane.disk_floor,
                    "steady_tenants": STEADY_TENANTS, "steady": STEADY,
                    "churn_tenant": CHURN_TENANT, "churn": CHURN,
                    "reuse_cluster": lane.reuse_cluster, "no_teardown": bool(no_teardown)})

    run_steps(_platform(lane, bool(no_teardown)), STEPS)
    print_final_success(f"K8s fleet-actuator soak STABLE over {lane.duration_s}s. Durable log: {lane.log.path}")
