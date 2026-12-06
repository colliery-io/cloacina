#!/usr/bin/env python3
# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
"""Package builds as Kubernetes Jobs, on a real cluster (CLOACINA-T-1412).

The `Build Jobs e2e (kind)` job of .github/workflows/ci.yml runs this script
against its kind cluster, after a helm install of the server with
`fleet.actuator=kubernetes` and `fleet.compiler.enabled=true`
(COLLIERY-I-0705). It uses only the Python standard library, `kubectl` and
`helm`, on the current kubeconfig context.

The checks, in order:

  1. Tenant cap. Five packages of one tenant, with the workers cordoned: 4
     build Jobs, the fifth row `pending`, the log line of the tenant cap.
     Then the workers are uncordoned; a sampler reads the Jobs each second
     until each row is `success`. Never more than 4 live Jobs. At the end the
     tenant namespace has no Job and no Deployment `cloacina-compiler`.
  2. Cache `volume`, ReadWriteOnce, on the cluster's default storage class:
     the build pods of the tenant of step 1 ran on one node, at the same
     time, with the claim `cloacina-compiler-cache`.
  3. Upgrade. A Deployment `cloacina-compiler` in two tenant namespaces, as
     an older server made them, and a `building` row with no Job; the
     server starts again: no Deployment after its first leader tick, and the
     row builds as a Job.
  4. A build Job deleted by hand while it builds (a Rust package): its row
     goes back to `pending` and a new Job builds it.
  5. Cluster cap. The server with `fleet.compiler.maxBuilds=2`, two tenants
     with three packages each: never more than 2 live Jobs in the cluster.
  6. OOM. The server with a build memory limit of 128Mi and a Rust package:
     the row ends `failed`, `build_error` names `OOMKilled`, and no new Job
     starts for it.

Each check prints `PASS [n]` with what it saw. A failed check prints the
state of the cluster and the server log, and the script ends with 1.

Run:  python3 scripts/build_jobs_e2e.py --key-file <file> \
          --cloacinactl target/debug/cloacinactl
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "examples" / "fixtures"
CHART = ROOT / "charts" / "cloacina-server"

NS = "cloacina-e2e"
RELEASE = "cloacina"
SERVER = f"deployment/{RELEASE}-cloacina-server"
SERVER_PODS = (
    f"app.kubernetes.io/name=cloacina-server,app.kubernetes.io/instance={RELEASE},"
    "app.kubernetes.io/component=server"
)
# The label of every build Job and its pod (CLOACINA-T-1409).
BUILD_LABEL = "cloacina.build"
COMPILER = "cloacina-compiler"
CACHE_CLAIM = "cloacina-compiler-cache"
TENANT_CAP = 4
# The server runs with CLOACINA_AUTOSCALE_INTERVAL_S=3: a tick each 3 s.
TICK_S = 3
PY_FIXTURE = FIXTURES / "build-jobs-py"
RUST_FIXTURE = FIXTURES / "helm-e2e-fetch-rust"


class CheckFailed(Exception):
    pass


def log(msg: str) -> None:
    print(msg, flush=True)


def tenant_ns(tenant: str) -> str:
    return f"cloacina-tenant-{tenant}"


# ---------------------------------------------------------------------------
# kubectl and helm
# ---------------------------------------------------------------------------


def run(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
    proc = subprocess.run(args, capture_output=True, text=True)
    if check and proc.returncode != 0:
        raise CheckFailed(
            f"`{' '.join(args)}` ended with {proc.returncode}: {proc.stderr.strip()[:800]}"
        )
    return proc


def kubectl(*args: str, check: bool = True) -> str:
    return run(["kubectl", *args], check=check).stdout


def kjson(*args: str) -> dict:
    return json.loads(kubectl(*args, "-o", "json"))


def wait_until(what: str, timeout_s: float, probe, interval_s: float = 2.0):
    """Call `probe` until it gives a true value; give that value."""
    deadline = time.time() + timeout_s
    while True:
        value = probe()
        if value:
            return value
        if time.time() > deadline:
            raise CheckFailed(f"timed out after {timeout_s:.0f} s: {what}")
        time.sleep(interval_s)


def worker_nodes() -> list[str]:
    nodes = kjson("get", "nodes")["items"]
    out = []
    for node in nodes:
        taints = node["spec"].get("taints") or []
        if any(t.get("key") == "node-role.kubernetes.io/control-plane" for t in taints):
            continue
        out.append(node["metadata"]["name"])
    return out


def cordon(nodes: list[str]) -> None:
    for node in nodes:
        kubectl("cordon", node)
    log(f"  cordoned: {' '.join(nodes)}")


def uncordon(nodes: list[str]) -> None:
    for node in nodes:
        kubectl("uncordon", node)
    log(f"  uncordoned: {' '.join(nodes)}")


def job_is_live(job: dict) -> bool:
    """A Job the server counts: no condition `Complete` or `Failed`."""
    for c in (job.get("status") or {}).get("conditions") or []:
        if c.get("status") == "True" and c.get("type") in ("Complete", "Failed"):
            return False
    return True


def build_jobs(namespace: str | None = None) -> list[dict]:
    where = ["-n", namespace] if namespace else ["-A"]
    items = kjson("get", "jobs", *where, "-l", BUILD_LABEL)["items"]
    return [
        {
            "namespace": j["metadata"]["namespace"],
            "name": j["metadata"]["name"],
            "uid": j["metadata"]["uid"],
            "build": j["metadata"]["labels"].get(BUILD_LABEL, ""),
            "live": job_is_live(j),
        }
        for j in items
    ]


def compiler_deployments() -> list[str]:
    items = kjson("get", "deployments", "-A")["items"]
    return [
        f"{d['metadata']['namespace']}/{d['metadata']['name']}"
        for d in items
        if d["metadata"]["name"] == COMPILER
    ]


def server_log() -> str:
    return kubectl(
        "logs", "-n", NS, "-l", SERVER_PODS, "--tail=-1", "--prefix", check=False
    )


def log_has(*parts: str) -> list[str]:
    return [line for line in server_log().splitlines() if all(p in line for p in parts)]


def server_pods() -> list[str]:
    out = kubectl("get", "pods", "-n", NS, "-l", SERVER_PODS, "-o", "name")
    return out.split()


def wait_server_rolled(old_pods: list[str]) -> None:
    kubectl("rollout", "status", SERVER, "-n", NS, "--timeout=5m")
    if old_pods:
        kubectl("wait", "--for=delete", *old_pods, "-n", NS, "--timeout=3m", check=False)


def helm_set(*pairs: str) -> None:
    old = server_pods()
    args = ["helm", "upgrade", RELEASE, str(CHART), "-n", NS, "--reuse-values"]
    for pair in pairs:
        args += ["--set", pair]
    run([*args, "--wait", "--timeout=8m"])
    log(f"  helm upgrade --reuse-values {' '.join('--set ' + p for p in pairs)}")
    wait_server_rolled(old)


# ---------------------------------------------------------------------------
# The REST API, through a port-forward
# ---------------------------------------------------------------------------


class Api:
    def __init__(self, key_file: Path, port: int):
        self.key = key_file.read_text().strip()
        self.port = port
        self.base = f"http://127.0.0.1:{port}"
        self.proc: subprocess.Popen | None = None

    def start(self) -> None:
        self.stop()
        self.proc = subprocess.Popen(
            ["kubectl", "port-forward", f"svc/{RELEASE}-cloacina-server",
             f"{self.port}:8080", "-n", NS],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )

        def ready():
            try:
                with urllib.request.urlopen(f"{self.base}/ready", timeout=3) as r:
                    return r.status == 200
            except Exception:
                return False

        wait_until("the server's /ready through the port-forward", 120, ready, 2)

    def stop(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            self.proc.terminate()
            self.proc.wait(timeout=10)
        self.proc = None

    def call(self, method: str, path: str, body=None, data: bytes | None = None,
             content_type: str | None = None):
        if body is not None:
            data = json.dumps(body).encode()
            content_type = "application/json"
        req = urllib.request.Request(f"{self.base}{path}", data=data, method=method)
        req.add_header("Authorization", f"Bearer {self.key}")
        if content_type:
            req.add_header("Content-Type", content_type)
        for attempt in range(5):
            try:
                with urllib.request.urlopen(req, timeout=30) as resp:
                    raw, code = resp.read().decode(), resp.status
                break
            except urllib.error.HTTPError as exc:
                raw, code = exc.read().decode(), exc.code
                break
            except (urllib.error.URLError, ConnectionError, TimeoutError):
                # A port-forward that lost its pod; one new start.
                if attempt == 4:
                    raise
                time.sleep(2)
                if self.proc is None or self.proc.poll() is not None:
                    self.start()
        try:
            return code, json.loads(raw) if raw else None
        except json.JSONDecodeError:
            return code, raw

    def create_tenant(self, tenant: str) -> None:
        code, body = self.call("POST", "/v1/tenants", {"name": tenant})
        if code not in (200, 201, 409):
            raise CheckFailed(f"create tenant {tenant}: HTTP {code}: {body}")
        log(f"  tenant {tenant}: HTTP {code}")

    def upload(self, tenant: str, package: Path) -> None:
        boundary = uuid.uuid4().hex
        data = (
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="file"; filename="{package.name}"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode() + package.read_bytes() + f"\r\n--{boundary}--\r\n".encode()
        code, body = self.call(
            "POST", f"/v1/tenants/{tenant}/workflows", data=data,
            content_type=f"multipart/form-data; boundary={boundary}",
        )
        if code // 100 != 2:
            raise CheckFailed(f"upload {package.name} to {tenant}: HTTP {code}: {body}")
        log(f"  upload {package.name} to {tenant}: HTTP {code}")

    def row(self, tenant: str, name: str) -> dict:
        code, body = self.call("GET", f"/v1/tenants/{tenant}/workflows/{name}/versions")
        if code != 200 or not isinstance(body, dict) or not body.get("items"):
            return {}
        return body["items"][0]


def statuses(api: Api, tenant: str, names: list[str]) -> dict[str, str]:
    return {n: api.row(tenant, n).get("build_status", "") for n in names}


def wait_rows(api: Api, tenant: str, names: list[str], timeout_s: float,
              want: tuple[str, ...] = ("success",)) -> dict[str, dict]:
    def done():
        rows = {n: api.row(tenant, n) for n in names}
        ended = {n: r for n, r in rows.items()
                 if r.get("build_status") in ("success", "failed", "skipped")}
        return rows if len(ended) == len(names) else None

    rows = wait_until(f"the builds of {tenant} end", timeout_s, done, 3)
    for name, r in rows.items():
        if r["build_status"] not in want:
            raise CheckFailed(
                f"{tenant}/{name}: {r['build_status']}, expected {want}: "
                f"{r.get('build_error')}")
    return rows


# ---------------------------------------------------------------------------
# Packages
# ---------------------------------------------------------------------------


class Packer:
    def __init__(self, cloacinactl: Path, work: Path):
        self.cloacinactl = cloacinactl
        self.work = work
        self.home = work / "home"
        self.home.mkdir(parents=True, exist_ok=True)

    def pack(self, src: Path, out_name: str) -> Path:
        out = self.work / f"{out_name}.cloacina"
        run([str(self.cloacinactl), "package", "pack", "--home", str(self.home),
             str(src), "--out", str(out)])
        return out

    def python(self, name: str) -> Path:
        """A copy of the Python fixture with the package name `name`."""
        module = name.replace("-", "_")
        src = self.work / "src" / name
        shutil.copytree(PY_FIXTURE, src)
        (src / "workflow" / "build_jobs_py").rename(src / "workflow" / module)
        manifest = src / "package.toml"
        manifest.write_text(
            manifest.read_text()
            .replace('"build-jobs-py"', f'"{name}"')
            .replace("build_jobs_py", module)
        )
        return self.pack(src, name)

    def rust(self) -> Path:
        return self.pack(RUST_FIXTURE, RUST_FIXTURE.name)


# ---------------------------------------------------------------------------
# A sampler of the Jobs and the build pods
# ---------------------------------------------------------------------------


class Sampler:
    """Reads the build Jobs (one namespace, or all) and their pods each second."""

    def __init__(self, namespace: str | None):
        self.namespace = namespace
        self.max_live = 0
        self.samples = 0
        self.max_running_pods = 0
        self.pods: dict[str, dict] = {}
        self.errors = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._loop, daemon=True)

    def __enter__(self):
        self._thread.start()
        return self

    def __exit__(self, *exc):
        self._stop.set()
        self._thread.join(timeout=15)

    def _loop(self):
        while not self._stop.is_set():
            try:
                self.sample()
            except Exception as exc:  # a failed read is retried next second
                self.errors += 1
                if self.errors < 5:
                    log(f"  sampler: read failed: {exc}")
            self._stop.wait(1)

    def sample(self):
        live = sum(1 for j in build_jobs(self.namespace) if j["live"])
        where = ["-n", self.namespace] if self.namespace else ["-A"]
        pods = kjson("get", "pods", *where, "-l", BUILD_LABEL)["items"]
        running = 0
        for pod in pods:
            name = pod["metadata"]["name"]
            phase = pod["status"].get("phase", "")
            if phase == "Running":
                running += 1
            seen = self.pods.setdefault(name, {"node": "", "claims": set(), "phases": set()})
            seen["node"] = pod["spec"].get("nodeName") or seen["node"]
            seen["phases"].add(phase)
            seen["tenant"] = pod["metadata"]["labels"].get("cloacina.tenant", "")
            for vol in pod["spec"].get("volumes") or []:
                claim = (vol.get("persistentVolumeClaim") or {}).get("claimName")
                if claim:
                    seen["claims"].add(claim)
        self.samples += 1
        self.max_live = max(self.max_live, live)
        self.max_running_pods = max(self.max_running_pods, running)


# ---------------------------------------------------------------------------
# The checks
# ---------------------------------------------------------------------------


def check_tenant_cap_and_cache(api: Api, packer: Packer, workers: list[str], results: dict):
    tenant = "bja"
    ns = tenant_ns(tenant)
    names = [f"bja-py-{i}" for i in range(1, 6)]
    packages = [packer.python(n) for n in names]
    api.create_tenant(tenant)

    cordon(workers)
    for p in packages:
        api.upload(tenant, p)
    wait_until(f"{TENANT_CAP} build Jobs in {ns}", 120,
               lambda: len(build_jobs(ns)) >= TENANT_CAP)
    # Ten ticks with the pods held: the count stays at the cap.
    counts = []
    for _ in range(10):
        counts.append(sum(1 for j in build_jobs(ns) if j["live"]))
        time.sleep(TICK_S)
    rows = statuses(api, tenant, names)
    log(f"  live Jobs over 10 ticks with the workers cordoned: {counts}")
    log(f"  rows: {rows}")
    waits = log_has("build waits: tenant cap 4", tenant)
    if max(counts) != TENANT_CAP or min(counts) != TENANT_CAP:
        raise CheckFailed(f"expected {TENANT_CAP} live Jobs at each tick, saw {counts}")
    if sorted(rows.values()) != ["building"] * 4 + ["pending"]:
        raise CheckFailed(f"expected 4 building rows and 1 pending: {rows}")
    if not waits:
        raise CheckFailed("no log line 'build waits: tenant cap 4' for the tenant")
    log(f"  server log: {waits[-1].strip()}")

    with Sampler(ns) as sampler:
        uncordon(workers)
        rows = wait_rows(api, tenant, names, 600)
        wait_until(f"no build Job left in {ns}", 180, lambda: not build_jobs(ns), 2)
    log(f"  rows: { {n: r['build_status'] for n, r in rows.items()} }")
    log(f"  sampler: {sampler.samples} samples, most live Jobs at once: {sampler.max_live}")
    if sampler.max_live > TENANT_CAP:
        raise CheckFailed(f"{sampler.max_live} live Jobs of one tenant, cap {TENANT_CAP}")
    deployments = kjson("get", "deployments", "-n", ns)["items"]
    compilers = [d["metadata"]["name"] for d in deployments if d["metadata"]["name"] == COMPILER]
    if compilers:
        raise CheckFailed(f"a Deployment {COMPILER} in {ns}")
    results["1 tenant cap 4, Jobs end and go, no compiler Deployment"] = (
        f"4 live Jobs at each of 10 ticks with 5 rows queued (4 building, 1 pending); "
        f"'build waits: tenant cap 4' logged; most live Jobs over {sampler.samples} "
        f"samples: {sampler.max_live}; 5 rows success; no Job and no Deployment "
        f"{COMPILER} in {ns} after")
    log(f"PASS [1] {results['1 tenant cap 4, Jobs end and go, no compiler Deployment']}")

    # Cache `volume`, ReadWriteOnce: one node, at the same time, one claim.
    claim = kjson("get", "pvc", CACHE_CLAIM, "-n", ns)
    modes = claim["spec"].get("accessModes")
    phase = claim["status"].get("phase")
    storage_class = claim["spec"].get("storageClassName")
    pv = kjson("get", "pv", claim["spec"]["volumeName"])
    provisioner = (pv["metadata"].get("annotations") or {}).get(
        "pv.kubernetes.io/provisioned-by", "")
    nodes = {p["node"] for p in sampler.pods.values() if p["node"]}
    claims = set().union(*(p["claims"] for p in sampler.pods.values())) if sampler.pods else set()
    log(f"  claim {CACHE_CLAIM}: {phase}, {modes}, class {storage_class}, "
        f"provisioner {provisioner}")
    log(f"  build pods seen: {len(sampler.pods)}, nodes: {sorted(nodes)}, claims: "
        f"{sorted(claims)}, most Running at once: {sampler.max_running_pods}")
    if modes != ["ReadWriteOnce"] or phase != "Bound":
        raise CheckFailed(f"claim {CACHE_CLAIM}: {phase} {modes}")
    if len(nodes) != 1:
        raise CheckFailed(f"the build pods of {tenant} ran on {sorted(nodes)}, not one node")
    if claims != {CACHE_CLAIM}:
        raise CheckFailed(f"the build pods mounted {sorted(claims)}")
    if sampler.max_running_pods < 2:
        raise CheckFailed("never two build pods of the tenant Running at once")
    results["6 cache volume ReadWriteOnce"] = (
        f"claim {CACHE_CLAIM} Bound, ReadWriteOnce, class {storage_class} "
        f"({provisioner}); {len(sampler.pods)} build pods on one node "
        f"{sorted(nodes)[0]} of {len(workers)} workers; up to "
        f"{sampler.max_running_pods} Running at once")
    log(f"PASS [6] {results['6 cache volume ReadWriteOnce']}")


def old_compiler_deployment(namespace: str) -> str:
    """The Deployment of a tenant compiler as an older server made it."""
    labels = {"app.kubernetes.io/name": COMPILER, "app.kubernetes.io/component": "compiler",
              "cloacina.managed": "true"}
    return json.dumps({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {"name": COMPILER, "namespace": namespace, "labels": labels},
        "spec": {
            "replicas": 1,
            "strategy": {"type": "Recreate"},
            "selector": {"matchLabels": {"app.kubernetes.io/name": COMPILER}},
            "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "automountServiceAccountToken": False,
                    "containers": [{
                        "name": COMPILER,
                        "image": "cloacina-compiler:e2e",
                        "imagePullPolicy": "Never",
                        "command": ["sleep", "3600"],
                        "resources": {"requests": {"cpu": "10m", "memory": "16Mi"}},
                    }],
                },
            },
        },
    })


def check_upgrade(api: Api, packer: Packer, workers: list[str], results: dict):
    tenant = "bju"
    ns = tenant_ns(tenant)
    name = "bju-py-1"
    package = packer.python(name)
    api.create_tenant(tenant)

    # A `building` row: the server claims it; its Job cannot start.
    cordon(workers)
    api.upload(tenant, package)
    job = wait_until(f"a build Job in {ns}", 120, lambda: build_jobs(ns), 2)[0]
    row = api.row(tenant, name)
    if row.get("build_status") != "building":
        raise CheckFailed(f"expected the row building: {row}")
    package_id = row["id"]

    # The server stops. The Job goes too: a row an older compiler pod held
    # is `building` with no Job. Each of two tenants gets the compiler
    # Deployment of an older server.
    old = server_pods()
    kubectl("scale", SERVER, "-n", NS, "--replicas=0")
    kubectl("wait", "--for=delete", *old, "-n", NS, "--timeout=3m", check=False)
    api.stop()
    kubectl("delete", "job", job["name"], "-n", ns, "--wait=true")
    for namespace in (tenant_ns("bja"), ns):
        proc = subprocess.run(["kubectl", "apply", "-f", "-"],
                              input=old_compiler_deployment(namespace),
                              capture_output=True, text=True)
        if proc.returncode != 0:
            raise CheckFailed(f"apply the old Deployment in {namespace}: {proc.stderr}")
        log(f"  {proc.stdout.strip()}")
    uncordon(workers)
    before = compiler_deployments()
    log(f"  compiler Deployments before the start: {before}")
    if len(before) != 2:
        raise CheckFailed(f"expected 2 old compiler Deployments: {before}")

    kubectl("scale", SERVER, "-n", NS, "--replicas=1")
    kubectl("rollout", "status", SERVER, "-n", NS, "--timeout=5m")
    api.start()
    wait_until("no Deployment cloacina-compiler in any namespace", 120,
               lambda: not compiler_deployments(), 2)
    rows = wait_rows(api, tenant, [name], 300)
    removed = log_has("the long-running compilers of an older server are removed")
    released = log_has("a building row had no build; back to pending", package_id)
    if not removed:
        raise CheckFailed("no log line of the removal of the old compilers")
    if not released:
        raise CheckFailed(f"no log line that {package_id} went back to pending")
    log(f"  server log: {removed[0].strip()}")
    log(f"  server log: {released[0].strip()}")
    results["5 upgrade"] = (
        f"2 old Deployments {COMPILER} (in {tenant_ns('bja')} and {ns}) gone after the "
        f"first leader tick; the building row with no Job went back to pending and "
        f"built as a Job: {rows[name]['build_status']}")
    log(f"PASS [5] {results['5 upgrade']}")


def check_hand_delete(api: Api, packer: Packer, results: dict):
    tenant = "bjd"
    ns = tenant_ns(tenant)
    package = packer.rust()
    name = RUST_FIXTURE.name
    api.create_tenant(tenant)
    api.upload(tenant, package)

    def running_job():
        jobs = build_jobs(ns)
        if not jobs:
            return None
        pods = kjson("get", "pods", "-n", ns, "-l", f"job-name={jobs[0]['name']}")["items"]
        if any(p["status"].get("phase") == "Running" for p in pods):
            return jobs[0]
        return None

    first = wait_until(f"a Running build pod in {ns}", 300, running_job, 2)
    # The pod builds: cargo fetches and compiles for some minutes.
    time.sleep(20)
    row = api.row(tenant, name)
    if row.get("build_status") != "building":
        raise CheckFailed(f"the build ended before the delete: {row}")
    package_id = row["id"]
    kubectl("delete", "job", first["name"], "-n", ns, "--wait=false")
    log(f"  deleted Job {first['name']} (uid {first['uid']}) while its pod was Running")

    def new_job():
        return [j for j in build_jobs(ns)
                if j["build"] == package_id and j["uid"] != first["uid"]]

    second = wait_until("a new build Job for the row", 120, new_job, 1)[0]
    log(f"  new Job {second['name']} (uid {second['uid']})")
    released = wait_until("the log line of the row back to pending", 60,
                          lambda: log_has("a building row had no build; back to pending",
                                          package_id), 2)
    log(f"  server log: {released[0].strip()}")
    rows = wait_rows(api, tenant, [name], 1200, want=("success", "failed"))
    end = rows[name]
    error = end.get("build_error") or ""
    # The fixture builds against the cloacina crates of crates.io. When this
    # tree's plugin interface or ABI is ahead of the last release, the
    # describe step refuses the library after the compile (as in the Helm
    # chart e2e). A failure of the Job itself is not that.
    if end["build_status"] == "failed" and (
        error.startswith("the build Job")
        or not any(s in error for s in ("plugin interface mismatch", "incompatible ABI version"))
    ):
        raise CheckFailed(f"the rebuild failed: {error}")
    wait_until(f"no build Job left in {ns}", 120, lambda: not build_jobs(ns), 2)
    detail = "success" if end["build_status"] == "success" else (
        "compiled; the describe refused the interface of the released crates")
    results["4 a Job deleted by hand"] = (
        f"Job deleted while its pod was Running; the row went back to pending "
        f"(server log) and Job uid {second['uid'][:8]} built it: {detail}")
    log(f"PASS [4] {results['4 a Job deleted by hand']}")


def check_cluster_cap(api: Api, packer: Packer, workers: list[str], results: dict):
    cap = 2
    helm_set(f"fleet.compiler.maxBuilds={cap}")
    api.start()
    tenants = {"bjb": [f"bjb-py-{i}" for i in range(1, 4)],
               "bjc": [f"bjc-py-{i}" for i in range(1, 4)]}
    packages = {t: [packer.python(n) for n in names] for t, names in tenants.items()}
    for t in tenants:
        api.create_tenant(t)

    cordon(workers)
    for t, files in packages.items():
        for p in files:
            api.upload(t, p)
    wait_until(f"{cap} build Jobs in the cluster", 120,
               lambda: len([j for j in build_jobs() if j["live"]]) >= cap)
    counts = []
    for _ in range(10):
        counts.append(sum(1 for j in build_jobs() if j["live"]))
        time.sleep(TICK_S)
    log(f"  live Jobs in the cluster over 10 ticks with the workers cordoned: {counts}")
    waits = log_has(f"build waits: cluster cap {cap}")
    if max(counts) != cap or min(counts) != cap:
        raise CheckFailed(f"expected {cap} live Jobs at each tick, saw {counts}")
    if not waits:
        raise CheckFailed(f"no log line 'build waits: cluster cap {cap}'")
    log(f"  server log: {waits[-1].strip()}")

    with Sampler(None) as sampler:
        uncordon(workers)
        for t, names in tenants.items():
            wait_rows(api, t, names, 600)
        wait_until("no build Job left in the cluster", 180, lambda: not build_jobs(), 2)
    log(f"  sampler: {sampler.samples} samples, most live Jobs at once: {sampler.max_live}")
    if sampler.max_live > cap:
        raise CheckFailed(f"{sampler.max_live} live Jobs in the cluster, cap {cap}")
    results["2 cluster cap 2"] = (
        f"2 live Jobs at each of 10 ticks with 6 rows of 2 tenants queued; "
        f"'build waits: cluster cap 2' logged; most live Jobs over {sampler.samples} "
        f"samples: {sampler.max_live}; 6 rows success")
    log(f"PASS [2] {results['2 cluster cap 2']}")


def check_oom(api: Api, packer: Packer, results: dict):
    limit = "128Mi"
    helm_set("fleet.compiler.maxBuilds=16",
             "fleet.compiler.resources.requests.memory=64Mi",
             f"fleet.compiler.resources.limits.memory={limit}")
    api.start()
    tenant = "bjo"
    ns = tenant_ns(tenant)
    name = RUST_FIXTURE.name
    api.create_tenant(tenant)
    api.upload(tenant, packer.rust())
    rows = wait_rows(api, tenant, [name], 900, want=("failed",))
    row = rows[name]
    error = row.get("build_error") or ""
    log(f"  build_error: {error}")
    if "OOMKilled" not in error:
        raise CheckFailed(f"build_error does not name OOMKilled: {error}")
    # No retry: five ticks later the row is still failed and has no Job.
    time.sleep(5 * TICK_S)
    again = api.row(tenant, name)
    jobs = [j for j in build_jobs(ns) if j["build"] == row["id"]]
    if again.get("build_status") != "failed" or jobs:
        raise CheckFailed(f"the row was tried again: {again.get('build_status')}, Jobs {jobs}")
    failed = log_has("builds: build failed", row["id"])
    if failed:
        log(f"  server log: {failed[0].strip()}")
    results["3 OOM"] = (
        f"memory limit {limit}: row failed with build_error '{error}'; "
        f"{5 * TICK_S} s later still failed, no Job for it")
    log(f"PASS [3] {results['3 OOM']}")


def diagnostics(label: str) -> None:
    log(f"\n===== DIAGNOSTICS: {label} =====")
    for args in (["get", "nodes", "-o", "wide"],
                 ["get", "jobs,pods,pvc,deployments", "-A", "-o", "wide"],
                 ["get", "events", "-A", "--sort-by=.lastTimestamp"]):
        log(f"$ kubectl {' '.join(args)}")
        log(kubectl(*args, check=False))
    log("----- server log (tail 300) -----")
    log("\n".join(server_log().splitlines()[-300:]))
    log("----- build pods (describe and log tail) -----")
    namespaces = sorted({p["metadata"]["namespace"] for p in
                         kjson("get", "pods", "-A", "-l", BUILD_LABEL)["items"]})
    for namespace in namespaces:
        log(kubectl("describe", "pods", "-n", namespace, "-l", BUILD_LABEL, check=False))
        log(kubectl("logs", "-n", namespace, "-l", BUILD_LABEL, "--tail=50", "--prefix",
                    check=False))
    log(f"===== END DIAGNOSTICS: {label} =====\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--key-file", type=Path, required=True,
                        help="a file with the server's bootstrap key")
    parser.add_argument("--cloacinactl", type=Path, required=True,
                        help="the cloacinactl binary, to pack the fixtures")
    parser.add_argument("--port", type=int, default=18090)
    args = parser.parse_args()

    version = kjson("version")["serverVersion"]["gitVersion"]
    log(f"Kubernetes server version: {version}")
    workers = worker_nodes()
    log(f"worker nodes: {workers}")
    if len(workers) < 2:
        log("error: the cache check needs two schedulable workers")
        return 2

    work = Path(tempfile.mkdtemp(prefix="build-jobs-e2e-"))
    packer = Packer(args.cloacinactl, work)
    api = Api(args.key_file, args.port)
    results: dict[str, str] = {}
    checks = [
        ("tenant cap and cache", lambda: check_tenant_cap_and_cache(api, packer, workers, results)),
        ("upgrade", lambda: check_upgrade(api, packer, workers, results)),
        ("a Job deleted by hand", lambda: check_hand_delete(api, packer, results)),
        ("cluster cap", lambda: check_cluster_cap(api, packer, workers, results)),
        ("OOM", lambda: check_oom(api, packer, results)),
    ]
    try:
        api.start()
        for label, check in checks:
            log(f"\n--- {label} ---")
            try:
                check()
            except Exception as exc:
                log(f"FAIL [{label}] {exc}")
                diagnostics(label)
                uncordon(workers)
                return 1
        left = compiler_deployments()
        if left:
            log(f"FAIL a Deployment {COMPILER} at the end: {left}")
            return 1
    finally:
        api.stop()
        shutil.rmtree(work, ignore_errors=True)

    log(f"\nKubernetes server version: {version}")
    log("RESULTS")
    for label in sorted(results):
        log(f"  PASS [{label}] {results[label]}")
    log(f"  PASS [end] no Deployment {COMPILER} in any namespace")
    return 0


if __name__ == "__main__":
    sys.exit(main())
