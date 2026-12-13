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

CLOACINA-T-1487 adds two checks (COLLIERY-I-0707). They run before the
cluster cap and the OOM, which change the server's defaults.

  7. Build limits. The lane's helm values set the caps
     (`fleet.compiler.buildCaps`). A Python package whose `[metadata.build]`
     asks for the caps: its Job has those requests and limits in both
     containers, `CARGO_BUILD_JOBS` of the CPU limit, `--build-timeout-s`, the
     deadline 420 s past it, and `--build-rlimit-mem` scaled to the memory
     limit. A package that asks for more memory than the cap is refused at
     upload with 400 `build_limits_refused`, and the message names the cap.
     The maintenance build that the Python package makes due gets the same
     values, the largest of its packages.
  8. Package sources. A pod in the namespace `build-jobs-sources` runs
     scripts/build_jobs_e2e_sources.py over HTTPS: a cargo registry with no
     login, and git behind a token. A test CA that the script makes signs
     the certificate. The CA reaches the server only as its extra CA bundle
     (`extraCaBundle.configMap`); the fetch step trusts it in addition to
     the image's CA store (CLOACINA-T-1497). The server allows the pod's
     address in the build egress (`fleet.compiler.egressCidrs`).
     `cloacinactl tenant package-source set` sets the registry (URL only) and
     the git token (from a file). The Rust fixture build-jobs-sources-rust
     fetches a crate of each. Its Job mounts both sources Secrets and the
     private folder in the `fetch` init container only; its `build.rs` fails
     the build when the build step can see a token. Both containers mount
     the Secret `cloacina-extra-ca-bundle`. Then a second tenant
     whose API git token is wrong and whose operator Secret
     `cloacina-package-sources-operator` holds the right one builds the same
     package: the git server sees the right token only. No token is in the
     server log or a `build_error`.

CLOACINA-T-1520 adds four checks (COLLIERY-I-0708), in
scripts/build_jobs_e2e_tenants.py: `tenantsfile` (the tenants file from the
chart values and from a ConfigMap), `poolsecrets` (the Secrets of a pool, and
a missing one), `workflowsecrets` (a Secret handed to one package only) and
`members` (the members of a tenant at an OIDC login, through a Dex in the
cluster).
They need an agent image (`fleet.agentImage`). They run after the package
sources and before the cluster cap and the OOM.

`--checks` picks checks by name (default: all). Each check prints `PASS [n]`
with what it saw. A failed check prints the state of the cluster and the
server log, and the script ends with 1.

Run:  python3 scripts/build_jobs_e2e.py --key-file <file> \
          --cloacinactl target/debug/cloacinactl
"""

from __future__ import annotations

import argparse
import base64
import json
import math
import secrets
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

# CLOACINA-T-1487: the package sources inside the cluster. The fixture's
# Cargo.toml names this host and the registry `e2e`.
SOURCES_FIXTURE = FIXTURES / "build-jobs-sources-rust"
SOURCES_SCRIPT = ROOT / "scripts" / "build_jobs_e2e_sources.py"
SOURCES_NS = "build-jobs-sources"
SOURCES_HOST = f"sources.{SOURCES_NS}.svc.cluster.local"
SOURCES_POD = "sources"
REGISTRY_NAME = "e2e"
REGISTRY_INDEX = f"sparse+https://{SOURCES_HOST}:8443/registry/index/"
GIT_HOST = f"{SOURCES_HOST}:8443"
# CLOACINA-T-1497: the test CA, as the server's extra CA bundle.
CA_CONFIG_MAP = "build-jobs-e2e-test-ca"
EXTRA_CA_SECRET = "cloacina-extra-ca-bundle"
EXTRA_CA_ENV = "CLOACINA_EXTRA_CA_BUNDLE"
GIT_SOURCE = "git-e2e"
# The fixture's build.rs looks for this prefix (examples/fixtures/build-jobs-sources-rust).
TOKEN_MARKER = "cloacina-e2e-secret-"
SOURCES_SECRET = "cloacina-package-sources"
OPERATOR_SECRET = "cloacina-package-sources-operator"
FETCH_ONLY_MOUNTS = ("/var/cloacina/package-sources", "/var/cloacina/fetch-private")
# The deadline of a build Job past its build timeout (JOB_DEADLINE_MARGIN_S).
DEADLINE_MARGIN_S = 420
DEFAULT_BUILD_TIMEOUT_S = 600

# The checks, by name, in the order they run.
CHECKS = ("tenant-cap", "upgrade", "hand-delete", "limits", "sources", "tenantsfile",
          "poolsecrets", "workflowsecrets", "members", "cluster-cap", "oom")


class CheckFailed(Exception):
    pass


def log(msg: str) -> None:
    print(msg, flush=True)


def tenant_ns(tenant: str) -> str:
    return f"cloacina-tenant-{tenant}"


# ---------------------------------------------------------------------------
# kubectl and helm
# ---------------------------------------------------------------------------


def run(args: list[str], check: bool = True, input: str | None = None) -> subprocess.CompletedProcess:
    proc = subprocess.run(args, capture_output=True, text=True, input=input)
    if check and proc.returncode != 0:
        raise CheckFailed(
            f"`{' '.join(args)}` ended with {proc.returncode}: {proc.stderr.strip()[:800]}"
        )
    return proc


def kubectl(*args: str, check: bool = True) -> str:
    return run(["kubectl", *args], check=check).stdout


def kjson(*args: str) -> dict:
    return json.loads(kubectl(*args, "-o", "json"))


def kapply(*objects: dict) -> None:
    """`kubectl apply` of `objects`, from stdin: a value in them is never an
    argument."""
    run(["kubectl", "apply", "-f", "-"],
        input=json.dumps({"apiVersion": "v1", "kind": "List", "items": list(objects)}))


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
        self.key_file = key_file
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

    def upload_raw(self, tenant: str, package: Path):
        boundary = uuid.uuid4().hex
        data = (
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="file"; filename="{package.name}"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode() + package.read_bytes() + f"\r\n--{boundary}--\r\n".encode()
        return self.call(
            "POST", f"/v1/tenants/{tenant}/workflows", data=data,
            content_type=f"multipart/form-data; boundary={boundary}",
        )

    def upload(self, tenant: str, package: Path) -> None:
        code, body = self.upload_raw(tenant, package)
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

    def python(self, name: str, build_section: str = "") -> Path:
        """A copy of the Python fixture with the package name `name`, and
        `build_section` as its `[metadata.build]` (CLOACINA-T-1487)."""
        module = name.replace("-", "_")
        src = self.work / "src" / name
        shutil.copytree(PY_FIXTURE, src)
        (src / "workflow" / "build_jobs_py").rename(src / "workflow" / module)
        manifest = src / "package.toml"
        text = (manifest.read_text()
                .replace('"build-jobs-py"', f'"{name}"')
                .replace("build_jobs_py", module))
        if build_section:
            text += f"\n[metadata.build]\n{build_section}"
        manifest.write_text(text)
        return self.pack(src, name)

    def rust(self) -> Path:
        return self.pack(RUST_FIXTURE, RUST_FIXTURE.name)

    def rust_sources(self) -> Path:
        return self.pack(SOURCES_FIXTURE, SOURCES_FIXTURE.name)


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


def rust_built(row: dict, what: str) -> str:
    """The end of the build of a Rust fixture: `success`, or compiled and
    refused by the describe step. Raise on any other end.

    The fixtures build against the cloacina crates of crates.io. When this
    tree's plugin interface or ABI is ahead of the last release, the describe
    step refuses the library after the compile (as in the Helm chart e2e). A
    failure of the Job itself, of the fetch or of the compile is not that.
    """
    error = row.get("build_error") or ""
    if row["build_status"] == "success":
        return "success"
    if row["build_status"] == "failed" and not error.startswith("the build Job") and any(
            s in error for s in ("plugin interface mismatch", "incompatible ABI version")):
        return "compiled; the describe refused the interface of the released crates"
    raise CheckFailed(f"{what} failed: {row['build_status']}: {error}")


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
    detail = rust_built(rows[name], "the rebuild")
    wait_until(f"no build Job left in {ns}", 120, lambda: not build_jobs(ns), 2)
    results["4 a Job deleted by hand"] = (
        f"Job deleted while its pod was Running; the row went back to pending "
        f"(server log) and Job uid {second['uid'][:8]} built it: {detail}")
    log(f"PASS [4] {results['4 a Job deleted by hand']}")


# ---------------------------------------------------------------------------
# CLOACINA-T-1487: build limits and package sources
# ---------------------------------------------------------------------------


def server_env() -> dict[str, str]:
    """The plain environment variables of the server container."""
    deploy = kjson("get", SERVER, "-n", NS)
    env = {}
    for c in deploy["spec"]["template"]["spec"]["containers"]:
        for e in c.get("env") or []:
            if "value" in e:
                env[e["name"]] = e["value"]
    return env


def cpu_millis(raw: str) -> int:
    raw = str(raw)
    return int(raw[:-1]) if raw.endswith("m") else int(float(raw) * 1000)


def memory_bytes(raw: str) -> int:
    raw = str(raw)
    for suffix, factor in (("Ki", 1 << 10), ("Mi", 1 << 20), ("Gi", 1 << 30), ("Ti", 1 << 40),
                           ("k", 10**3), ("M", 10**6), ("G", 10**9), ("T", 10**12)):
        if raw.endswith(suffix):
            return int(float(raw[:-len(suffix)]) * factor)
    return int(raw)


def size_bytes(raw: str) -> int:
    """A `--build-rlimit-mem` value: K, M and G are powers of 1024."""
    shift = {"K": 10, "M": 20, "G": 30}.get(raw[-1:].upper())
    return int(raw[:-1]) << shift if shift else int(raw)


def scaled_rlimit(rlimit: str, default_memory: str, memory: str) -> str:
    """The server's `scaled_rlimit_mem`: the operator's ratio applied to the
    declared memory limit, up to a whole MiB."""
    bytes_ = -(-memory_bytes(memory) * size_bytes(rlimit) // memory_bytes(default_memory))
    return f"{-(-bytes_ // (1 << 20))}M"


def arg_after(args: list[str], flag: str) -> str | None:
    return args[args.index(flag) + 1] if flag in args else None


def env_of(container: dict) -> dict[str, str]:
    return {e["name"]: e.get("value", "") for e in container.get("env") or []}


def job_objects(namespace: str) -> list[dict]:
    return kjson("get", "jobs", "-n", namespace, "-l", BUILD_LABEL)["items"]


def package_job(namespace: str) -> dict | None:
    jobs = [j for j in job_objects(namespace)
            if j["metadata"]["labels"].get(BUILD_LABEL) != "maintenance"]
    return jobs[0] if jobs else None


def check_job_values(job: dict, want: dict, containers: list[str]) -> str:
    """The values of a build Job against `want`: requests, limits,
    `CARGO_BUILD_JOBS`, `--build-timeout-s`, `--build-rlimit-mem` and the
    deadline. Each container of `containers`."""
    pod = job["spec"]["template"]["spec"]
    by_name = {c["name"]: c for c in (pod.get("initContainers") or []) + pod["containers"]}
    jobs = str(math.ceil(cpu_millis(want["cpu_limit"]) / 1000))
    for name in containers:
        c = by_name.get(name)
        if c is None:
            raise CheckFailed(f"Job {job['metadata']['name']} has no container {name}")
        r = c.get("resources") or {}
        seen = {
            "cpu_request": cpu_millis(r.get("requests", {}).get("cpu", "0")),
            "memory_request": memory_bytes(r.get("requests", {}).get("memory", "0")),
            "cpu_limit": cpu_millis(r.get("limits", {}).get("cpu", "0")),
            "memory_limit": memory_bytes(r.get("limits", {}).get("memory", "0")),
        }
        expected = {
            "cpu_request": cpu_millis(want["cpu_request"]),
            "memory_request": memory_bytes(want["memory_request"]),
            "cpu_limit": cpu_millis(want["cpu_limit"]),
            "memory_limit": memory_bytes(want["memory_limit"]),
        }
        if seen != expected:
            raise CheckFailed(f"{name}: resources {r}, expected {want}")
        if env_of(c).get("CARGO_BUILD_JOBS") != jobs:
            raise CheckFailed(f"{name}: CARGO_BUILD_JOBS={env_of(c).get('CARGO_BUILD_JOBS')}, "
                              f"expected {jobs}")
        args = c.get("args") or []
        if arg_after(args, "--build-timeout-s") != want["timeout_arg"]:
            raise CheckFailed(f"{name}: --build-timeout-s {arg_after(args, '--build-timeout-s')}, "
                              f"expected {want['timeout_arg']}")
        if arg_after(args, "--build-rlimit-mem") != want["rlimit"]:
            raise CheckFailed(f"{name}: --build-rlimit-mem {arg_after(args, '--build-rlimit-mem')}, "
                              f"expected {want['rlimit']}")
    deadline = job["spec"].get("activeDeadlineSeconds")
    if deadline != want["timeout_s"] + DEADLINE_MARGIN_S:
        raise CheckFailed(f"activeDeadlineSeconds {deadline}, expected "
                          f"{want['timeout_s'] + DEADLINE_MARGIN_S}")
    return (f"requests {want['cpu_request']}/{want['memory_request']}, limits "
            f"{want['cpu_limit']}/{want['memory_limit']}, CARGO_BUILD_JOBS={jobs}, "
            f"--build-timeout-s {want['timeout_arg']}, deadline {deadline} s, "
            f"--build-rlimit-mem {want['rlimit']} in {', '.join(containers)}")


def check_build_limits(api: Api, packer: Packer, workers: list[str], results: dict):
    env = server_env()
    caps = {k: env.get(f"CLOACINA_TENANT_COMPILER_MAX_{k}") for k in
            ("CPU_REQUEST", "MEMORY_REQUEST", "CPU_LIMIT", "MEMORY_LIMIT", "BUILD_TIMEOUT_S")}
    unset = [k for k, v in caps.items() if not v]
    if unset:
        raise CheckFailed(f"the lane's helm values must set fleet.compiler.buildCaps: "
                          f"{', '.join(unset)} not set")
    declared = {"cpu_request": "250m", "memory_request": "512Mi",
                "cpu_limit": caps["CPU_LIMIT"], "memory_limit": caps["MEMORY_LIMIT"],
                "timeout_s": int(caps["BUILD_TIMEOUT_S"])}
    if (cpu_millis(declared["cpu_request"]) > cpu_millis(caps["CPU_REQUEST"])
            or memory_bytes(declared["memory_request"]) > memory_bytes(caps["MEMORY_REQUEST"])):
        raise CheckFailed(f"the request caps {caps} are below 250m and 512Mi")
    over_memory = "64Gi"
    if memory_bytes(over_memory) <= memory_bytes(caps["MEMORY_LIMIT"]):
        raise CheckFailed(f"the memory limit cap {caps['MEMORY_LIMIT']} is not below {over_memory}")
    section = "".join(f'{k} = "{v}"\n' if isinstance(v, str) else f"{k} = {v}\n"
                      for k, v in declared.items())
    rlimit_default = env.get("CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM", "8G")
    default_memory = env["CLOACINA_TENANT_COMPILER_MEMORY_LIMIT"]
    want = {**declared, "timeout_arg": str(declared["timeout_s"]),
            "rlimit": scaled_rlimit(rlimit_default, default_memory, declared["memory_limit"])}

    tenant = "bjl"
    ns = tenant_ns(tenant)
    api.create_tenant(tenant)

    # Over the cap: refused at upload, and the message names the cap.
    over_name = "bjl-over"
    code, body = api.upload_raw(
        tenant, packer.python(over_name, f'memory_limit = "{over_memory}"\n'))
    message = body.get("error", "") if isinstance(body, dict) else str(body)
    log(f"  upload {over_name} (memory_limit {over_memory}): HTTP {code}: {body}")
    cap_text = f"cap of '{caps['MEMORY_LIMIT']}'"
    if code != 400 or not isinstance(body, dict) or body.get("code") != "build_limits_refused" \
            or cap_text not in message:
        raise CheckFailed(f"expected 400 build_limits_refused naming the {cap_text}: "
                          f"HTTP {code}: {body}")
    if api.row(tenant, over_name):
        raise CheckFailed(f"the refused package {over_name} has a row")

    # Within the caps: the Job has the declared values.
    name = "bjl-limits"
    log(f"  [metadata.build] of {name}: {section.strip().replace(chr(10), ', ')}")
    api.upload(tenant, packer.python(name, section))
    job = wait_until(f"the build Job of {name}", 120, lambda: package_job(ns), 0.5)
    package_values = check_job_values(job, want, ["fetch", COMPILER])
    log(f"  package Job {job['metadata']['name']}: {package_values}")

    # The maintenance build the Python package makes due: the workers are
    # cordoned once the package's pod is placed, so the maintenance pod waits
    # and its Job can be read.
    def placed():
        pods = kjson("get", "pods", "-n", ns, "-l",
                     f"job-name={job['metadata']['name']}")["items"]
        return any(p["spec"].get("nodeName") for p in pods)

    wait_until(f"the pod of {name} placed on a node", 120, placed, 0.5)
    cordon(workers)
    try:
        wait_rows(api, tenant, [name], 600)
        maintenance = wait_until(
            f"a maintenance Job in {ns}", 120,
            lambda: [j for j in job_objects(ns)
                     if j["metadata"]["labels"].get(BUILD_LABEL) == "maintenance"], 1)[0]
    finally:
        uncordon(workers)
    defaults = {
        "cpu_request": env["CLOACINA_TENANT_COMPILER_CPU_REQUEST"],
        "memory_request": env["CLOACINA_TENANT_COMPILER_MEMORY_REQUEST"],
        "cpu_limit": env["CLOACINA_TENANT_COMPILER_CPU_LIMIT"],
        "memory_limit": default_memory,
    }
    largest = {k: max(defaults[k], declared[k], key=cpu_millis if k.startswith("cpu")
                      else memory_bytes) for k in defaults}
    default_timeout = int(env.get("CLOACINA_TENANT_COMPILER_BUILD_TIMEOUT_S")
                          or DEFAULT_BUILD_TIMEOUT_S)
    largest_rlimit = max(rlimit_default, want["rlimit"], key=size_bytes)
    want_maintenance = {**largest, "timeout_s": max(default_timeout, declared["timeout_s"]),
                        "timeout_arg": str(max(default_timeout, declared["timeout_s"])),
                        "rlimit": largest_rlimit}
    pod = maintenance["spec"]["template"]["spec"]
    # CLOACINA-T-1496: a maintenance build has the fetch init container too.
    init = pod.get("initContainers") or []
    if [c["name"] for c in init] != ["fetch"]:
        raise CheckFailed(f"the maintenance Job has init containers {[c['name'] for c in init]}, "
                          "expected fetch")
    for c in (init[0], pod["containers"][0]):
        if "--maintenance" not in (c.get("args") or []):
            raise CheckFailed(f"{c['name']} of the maintenance Job does not run --maintenance")
    maintenance_values = check_job_values(maintenance, want_maintenance, ["fetch", COMPILER])
    log(f"  maintenance Job {maintenance['metadata']['name']}: {maintenance_values}")
    wait_until(f"no live build Job left in {ns}", 300,
               lambda: not [j for j in build_jobs(ns) if j["live"]], 2)

    results["7 build limits"] = (
        f"upload over the cap (memory_limit {over_memory}) refused: 400 build_limits_refused, "
        f"'{cap_text}' in the message, no row; package Job: {package_values}; "
        f"maintenance Job (defaults {defaults}): {maintenance_values}")
    log(f"PASS [7] {results['7 build limits']}")


def make_test_ca(ca_dir: Path) -> None:
    """A CA for the sources pod of the lane: `ca.crt`, `ca.key`. The server
    gets `ca.crt` as its extra CA bundle (CLOACINA-T-1497)."""
    ca_dir.mkdir(parents=True, exist_ok=True)
    config = ca_dir / "openssl.cnf"
    config.write_text(
        "[req]\ndistinguished_name = dn\n[dn]\n"
        "[v3_ca]\nbasicConstraints = critical,CA:TRUE\n"
        "keyUsage = critical,keyCertSign,cRLSign\nsubjectKeyIdentifier = hash\n")
    run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
         "-subj", "/CN=cloacina build jobs e2e test CA", "-config", str(config),
         "-extensions", "v3_ca", "-keyout", str(ca_dir / "ca.key"),
         "-out", str(ca_dir / "ca.crt")])
    log(f"test CA written to {ca_dir}")


def issue_server_cert(ca_dir: Path, out: Path, host: str) -> None:
    out.mkdir(parents=True, exist_ok=True)
    config = out / "openssl.cnf"
    config.write_text(
        "[req]\ndistinguished_name = dn\n[dn]\n"
        "[v3_srv]\nbasicConstraints = CA:FALSE\n"
        "keyUsage = critical,digitalSignature,keyEncipherment\n"
        f"extendedKeyUsage = serverAuth\nsubjectAltName = DNS:{host}\n")
    run(["openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={host}",
         "-config", str(config), "-keyout", str(out / "tls.key"), "-out", str(out / "tls.csr")])
    run(["openssl", "x509", "-req", "-in", str(out / "tls.csr"), "-CA", str(ca_dir / "ca.crt"),
         "-CAkey", str(ca_dir / "ca.key"), "-set_serial", str(secrets.randbits(63)),
         "-days", "2", "-extfile", str(config), "-extensions", "v3_srv",
         "-out", str(out / "tls.crt")])


def b64(raw: bytes | str) -> str:
    return base64.b64encode(raw.encode() if isinstance(raw, str) else raw).decode()


def secret_text(namespace: str, name: str, key: str) -> str | None:
    proc = run(["kubectl", "get", "secret", name, "-n", namespace, "-o", "json"], check=False)
    if proc.returncode != 0:
        return None
    data = json.loads(proc.stdout).get("data") or {}
    return base64.b64decode(data.get(key, "")).decode()


def deploy_sources(ca_dir: Path, work: Path, token: str) -> str:
    """Run the package sources pod; give its address."""
    image = server_env()["CLOACINA_TENANT_COMPILER_IMAGE"]
    tls = work / "sources-tls"
    issue_server_cert(ca_dir, tls, SOURCES_HOST)
    labels = {"app": "build-jobs-sources"}
    meta = lambda name: {"name": name, "namespace": SOURCES_NS}  # noqa: E731
    kapply({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": SOURCES_NS}})
    kapply(
        {"apiVersion": "v1", "kind": "Secret", "metadata": meta("sources-tls"),
         "type": "kubernetes.io/tls",
         "data": {"tls.crt": b64((tls / "tls.crt").read_bytes()),
                  "tls.key": b64((tls / "tls.key").read_bytes())}},
        {"apiVersion": "v1", "kind": "Secret", "metadata": meta("sources-token"),
         "data": {"token": b64(token)}},
        {"apiVersion": "v1", "kind": "ConfigMap", "metadata": meta("sources-script"),
         "data": {"sources.py": SOURCES_SCRIPT.read_text()}},
        {"apiVersion": "v1", "kind": "Service", "metadata": meta(SOURCES_POD),
         "spec": {"clusterIP": "None", "selector": labels,
                  "ports": [{"name": "https", "port": 8443}]}},
        {"apiVersion": "v1", "kind": "Pod", "metadata": {**meta(SOURCES_POD), "labels": labels},
         "spec": {
             "automountServiceAccountToken": False,
             "containers": [{
                 "name": "sources",
                 "image": image,
                 "imagePullPolicy": "IfNotPresent",
                 "command": ["python3", "-u", "/srv/sources.py"],
                 "env": [{"name": "SOURCES_HOST", "value": SOURCES_HOST}],
                 "readinessProbe": {"tcpSocket": {"port": 8443}, "periodSeconds": 2},
                 "resources": {"requests": {"cpu": "50m", "memory": "64Mi"}},
                 "volumeMounts": [
                     {"name": "script", "mountPath": "/srv"},
                     {"name": "tls", "mountPath": "/etc/sources/tls", "readOnly": True},
                     {"name": "token", "mountPath": "/etc/sources/token", "readOnly": True},
                 ],
             }],
             "volumes": [
                 {"name": "script", "configMap": {"name": "sources-script"}},
                 {"name": "tls", "secret": {"secretName": "sources-tls"}},
                 {"name": "token", "secret": {"secretName": "sources-token"}},
             ],
         }},
    )
    kubectl("wait", "--for=condition=Ready", f"pod/{SOURCES_POD}", "-n", SOURCES_NS,
            "--timeout=300s")
    checked = wait_until("the self-check line of the sources pod", 60,
                         lambda: [line for line in source_log() if line.startswith("self-check:")])
    log(f"  sources pod: {checked[0]}")
    if checked[0] != "self-check: no login 401, wrong token 401, token 200":
        raise CheckFailed(f"the git server of the lane does not check the token: {checked[0]}")
    pod = kjson("get", "pod", SOURCES_POD, "-n", SOURCES_NS)
    return pod["status"]["podIP"]


def source_log() -> list[str]:
    return kubectl("logs", f"pod/{SOURCES_POD}", "-n", SOURCES_NS, check=False).splitlines()


class Ctl:
    """cloacinactl against the port-forward, with the bootstrap key from its
    file."""

    def __init__(self, binary: Path, home: Path, api: Api):
        self.binary, self.home, self.api = binary, home, api

    def __call__(self, *args: str) -> str:
        return run([str(self.binary), "--home", str(self.home), "--server", self.api.base,
                    "--api-key", f"file:{self.api.key_file}", *args]).stdout

    def set_sources(self, tenant: str, token_file: Path) -> None:
        self("tenant", "package-source", "set", tenant, REGISTRY_NAME,
             "--kind", "cargo-registry", "--url", REGISTRY_INDEX)
        self("tenant", "package-source", "set", tenant, GIT_SOURCE,
             "--kind", "git-https", "--host", GIT_HOST, "--token-file", str(token_file))
        log(f"  cloacinactl tenant package-source set {tenant} {REGISTRY_NAME} "
            f"--kind cargo-registry --url {REGISTRY_INDEX}")
        log(f"  cloacinactl tenant package-source set {tenant} {GIT_SOURCE} "
            f"--kind git-https --host {GIT_HOST} --token-file <file>")


def check_fetch_split(job: dict) -> str:
    """The fetch init container mounts the sources Secrets and the private
    folder; the build container mounts and reads none of them."""
    pod = job["spec"]["template"]["spec"]
    fetch = [c for c in pod.get("initContainers") or [] if c["name"] == "fetch"]
    build = [c for c in pod["containers"] if c["name"] == COMPILER]
    if len(fetch) != 1 or len(build) != 1:
        raise CheckFailed(f"expected an init container fetch and a container {COMPILER}: "
                          f"{[c['name'] for c in (pod.get('initContainers') or [])]} "
                          f"{[c['name'] for c in pod['containers']]}")
    fetch, build = fetch[0], build[0]
    volumes = {v["name"]: v for v in pod.get("volumes") or []}
    for secret in (OPERATOR_SECRET, SOURCES_SECRET):
        vol = (volumes.get(secret) or {}).get("secret") or {}
        if vol.get("secretName") != secret or vol.get("optional") is not True:
            raise CheckFailed(f"no optional Secret volume {secret}: {volumes.get(secret)}")
    fetch_paths = {m["mountPath"] for m in fetch.get("volumeMounts") or []}
    for path in [f"{FETCH_ONLY_MOUNTS[0]}/{OPERATOR_SECRET}", f"{FETCH_ONLY_MOUNTS[0]}/{SOURCES_SECRET}",
                 FETCH_ONLY_MOUNTS[1]]:
        if path not in fetch_paths:
            raise CheckFailed(f"the fetch container does not mount {path}")
    hidden = {OPERATOR_SECRET, SOURCES_SECRET, "fetch-private"}
    for m in build.get("volumeMounts") or []:
        if m["name"] in hidden or m["mountPath"].startswith(FETCH_ONLY_MOUNTS):
            raise CheckFailed(f"the build container mounts {m}")
    for e in build.get("env") or []:
        ref = ((e.get("valueFrom") or {}).get("secretKeyRef") or {}).get("name")
        if ref in hidden:
            raise CheckFailed(f"the build container reads {ref} in env {e['name']}")
    for e in build.get("envFrom") or []:
        if (e.get("secretRef") or {}).get("name") in hidden:
            raise CheckFailed(f"the build container reads {e}")
    # CLOACINA-T-1497: the fetch trusts the server's extra CA bundle.
    ca_volume = (volumes.get("extra-ca") or {}).get("secret") or {}
    if ca_volume.get("secretName") != EXTRA_CA_SECRET:
        raise CheckFailed(f"no Secret volume {EXTRA_CA_SECRET}: {volumes.get('extra-ca')}")
    for c in (fetch, build):
        if not any(m["name"] == "extra-ca" for m in c.get("volumeMounts") or []):
            raise CheckFailed(f"{c['name']} does not mount {EXTRA_CA_SECRET}")
        if EXTRA_CA_ENV not in env_of(c):
            raise CheckFailed(f"{c['name']} has no {EXTRA_CA_ENV}")
    return (f"fetch mounts {OPERATOR_SECRET} and {SOURCES_SECRET} (optional) and the private "
            f"folder; {COMPILER} mounts none and reads no sources Secret in its env; both mount "
            f"{EXTRA_CA_SECRET} and set {EXTRA_CA_ENV}")


def build_with_sources(api: Api, packer: Packer, tenant: str) -> tuple[str, str, list[str]]:
    """Upload the sources fixture to `tenant`; give the Job check, the end of
    the build and the lines of the sources pod while it ran."""
    ns = tenant_ns(tenant)
    name = SOURCES_FIXTURE.name
    mark = len(source_log())
    api.upload(tenant, packer.rust_sources())
    job = wait_until(f"the build Job of {name} in {ns}", 300, lambda: package_job(ns), 1)
    split = check_fetch_split(job)
    log(f"  Job {job['metadata']['name']}: {split}")
    rows = wait_rows(api, tenant, [name], 1800, want=("success", "failed"))
    end = rust_built(rows[name], f"the build of {name} in {tenant}")
    wait_until(f"no build Job of {name} left in {ns}", 180, lambda: not package_job(ns), 2)
    lines = source_log()[mark:]
    log(f"  sources pod while it built: {len(lines)} requests")
    for line in lines:
        log(f"    {line}")
    downloaded = "GET /registry/dl/e2e-registry-dep/0.1.0/download 200"
    if not any(line == downloaded for line in lines):
        raise CheckFailed(f"the registry crate was not downloaded: no line '{downloaded}'")
    if not any("git-upload-pack" in line and line.endswith(" 200 auth=ok") for line in lines):
        raise CheckFailed("no git-upload-pack request with the token")
    if any(line.endswith("auth=wrong") for line in lines):
        raise CheckFailed("the git server got a wrong token")
    return split, end, lines


def check_package_sources(api: Api, packer: Packer, cloacinactl: Path, results: dict):
    work = packer.work / "sources"
    work.mkdir(parents=True, exist_ok=True)
    ca_dir = work / "ca"
    make_test_ca(ca_dir)
    token = TOKEN_MARKER + secrets.token_hex(16)
    wrong = TOKEN_MARKER + "wrong-" + secrets.token_hex(16)
    token_file, wrong_file = work / "token", work / "wrong-token"
    for path, value in ((token_file, token), (wrong_file, wrong)):
        path.write_text(value)
        path.chmod(0o600)

    ip = deploy_sources(ca_dir, work, token)
    log(f"  sources pod address: {ip}")
    # CLOACINA-T-1497: the test CA reaches the build only as the server's
    # extra CA bundle; the compiler image does not trust it.
    kapply({"apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": CA_CONFIG_MAP, "namespace": NS},
            "data": {"ca-bundle.pem": (ca_dir / "ca.crt").read_text()}})
    helm_set(f"fleet.compiler.egressCidrs={{{ip}/32}}",
             f"extraCaBundle.configMap={CA_CONFIG_MAP}")
    api.start()
    ctl = Ctl(cloacinactl, packer.home, api)

    # The tenant's own sources: the registry with no login, git with the token.
    tenant = "bjs"
    ns = tenant_ns(tenant)
    api.create_tenant(tenant)
    ctl.set_sources(tenant, token_file)
    listing = ctl("tenant", "package-source", "list", tenant, "-o", "json")
    if token in listing:
        raise CheckFailed("the package source listing shows the token")
    log(f"  cloacinactl tenant package-source list {tenant}: {listing.strip()}")
    split, end, _ = build_with_sources(api, packer, tenant)
    stored = secret_text(ns, SOURCES_SECRET, "git-credentials") or ""
    config = secret_text(ns, SOURCES_SECRET, "cargo-config.toml") or ""
    if token not in stored or f"[registries.{REGISTRY_NAME}]" not in config:
        raise CheckFailed(f"the Secret {SOURCES_SECRET} in {ns} does not hold the two sources")
    policy = kjson("get", "networkpolicy", COMPILER, "-n", ns)
    log(f"  NetworkPolicy {COMPILER} egress: {json.dumps(policy['spec']['egress'])}")
    results["8 package sources"] = (
        f"{tenant}: cloacinactl set registry '{REGISTRY_NAME}' (URL only) and git with a "
        f"token from a file, both over HTTPS with the test CA in extraCaBundle only; the "
        f"server wrote both into {SOURCES_SECRET}; "
        f"{split}; build.rs found no token in the build step; the fetch downloaded the "
        f"registry crate and cloned the git repository with the token; build: {end}")
    log(f"PASS [8] {results['8 package sources']}")

    # The operator's Secret wins: the API token is wrong, the Secret's right.
    tenant = "bjp"
    ns = tenant_ns(tenant)
    api.create_tenant(tenant)
    ctl.set_sources(tenant, wrong_file)
    if kubectl("get", "namespace", ns, check=False).strip() == "":
        kubectl("create", "namespace", ns)
    kapply({"apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": OPERATOR_SECRET, "namespace": ns},
            "stringData": {
                "git-credentials": f"https://x-access-token:{token}@{GIT_HOST}\n",
                "known_hosts": "",
                "cargo-config.toml": (f'[registries.{REGISTRY_NAME}]\nindex = "{REGISTRY_INDEX}"\n'
                                      "\n[net]\ngit-fetch-with-cli = true\n"),
                "cargo-credentials.toml": "",
                "python-index-url": "",
            }})
    log(f"  {OPERATOR_SECRET} in {ns}: the right token; the API holds a wrong one")
    split, end, _ = build_with_sources(api, packer, tenant)
    if wrong not in (secret_text(ns, SOURCES_SECRET, "git-credentials") or ""):
        raise CheckFailed(f"the server's Secret {SOURCES_SECRET} in {ns} does not hold the "
                          "API's token")

    # No token in the server log or in a build error.
    leaked = [label for label, value in (("token", token), ("wrong token", wrong))
              if value in server_log()]
    for t in ("bjs", "bjp"):
        error = api.row(t, SOURCES_FIXTURE.name).get("build_error") or ""
        if token in error or wrong in error:
            leaked.append(f"build_error of {t}")
    if leaked:
        raise CheckFailed(f"a token is in the server log or a build error: {leaked}")
    results["9 operator Secret wins"] = (
        f"{tenant}: the API's git token is wrong and {OPERATOR_SECRET} holds the right one; "
        f"the git server saw only the right token; build: {end}; no token in the server "
        f"log or a build_error")
    log(f"PASS [9] {results['9 operator Secret wins']}")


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
    if kubectl("get", "pod", SOURCES_POD, "-n", SOURCES_NS, "--ignore-not-found",
               check=False).strip():
        log("----- package sources pod (tail 100) -----")
        log("\n".join(source_log()[-100:]))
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
    parser.add_argument("--checks", default=",".join(CHECKS),
                        help=f"the checks to run, comma separated (default all: {','.join(CHECKS)})")
    args = parser.parse_args()

    selected = [c.strip() for c in args.checks.split(",") if c.strip()]
    unknown = [c for c in selected if c not in CHECKS]
    if unknown:
        parser.error(f"unknown checks {unknown}; known: {', '.join(CHECKS)}")

    version = kjson("version")["serverVersion"]["gitVersion"]
    log(f"Kubernetes server version: {version}")
    workers = worker_nodes()
    log(f"worker nodes: {workers}")
    if "tenant-cap" in selected and len(workers) < 2:
        log("error: the cache check needs two schedulable workers")
        return 2

    work = Path(tempfile.mkdtemp(prefix="build-jobs-e2e-"))
    packer = Packer(args.cloacinactl, work)
    api = Api(args.key_file, args.port)
    results: dict[str, str] = {}
    by_name = {
        "tenant-cap": lambda: check_tenant_cap_and_cache(api, packer, workers, results),
        "upgrade": lambda: check_upgrade(api, packer, workers, results),
        "hand-delete": lambda: check_hand_delete(api, packer, results),
        "limits": lambda: check_build_limits(api, packer, workers, results),
        "sources": lambda: check_package_sources(api, packer, args.cloacinactl, results),
        "cluster-cap": lambda: check_cluster_cap(api, packer, workers, results),
        "oom": lambda: check_oom(api, packer, results),
    }
    for name in tenants_checks.CHECKS:
        by_name[name] = (lambda name=name: tenants_checks.run_check(
            name, api, packer, args.cloacinactl, args.port, results))
    checks = [(name, by_name[name]) for name in CHECKS if name in selected]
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
    # scripts/build_jobs_e2e_tenants.py imports this module by its name.
    sys.modules.setdefault("build_jobs_e2e", sys.modules["__main__"])
    import build_jobs_e2e_tenants as tenants_checks

    sys.exit(main())
