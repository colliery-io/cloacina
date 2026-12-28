#!/usr/bin/env python3
# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
"""The tenants file, pool Secrets and workflow secrets on a real cluster
(CLOACINA-T-1520, design CLOACINA-D-0023 section 4).

scripts/build_jobs_e2e.py runs these checks by name (`--checks`), after a
helm install with `fleet.actuator=kubernetes` and an agent image
(`fleet.agentImage`). Each check makes its own tenants, and at the end takes
them out of the file and deletes them.

  tenantsfile
    1. `tenants.items` with two tenants: both are listed with `managed_by:
       file`, `GET /v1/tenants-file` declares them and their pools, and
       `cloacinactl tenant pool set` on a declared pool gets 409
       `declared_in_tenants_file`.
    2. A pool's `memory_limit` changes in the values (`helm upgrade`): the
       agent Deployment changes; the script prints the delay. The server
       pods keep their UID and restart count.
    3. `tenants.existingConfigMap`: a ConfigMap the script owns; a
       `kubectl apply` of a new `memory_limit` gives the same result.
    6. A tenant taken out of the file: still listed, `undeclared`, its
       agents still run.
  poolsecrets
    4. Pool `a` names an env Secret and a file Secret; pool `b` names an env
       Secret and `tenant_env: false`. In the agent pods: `a` has the
       variables of its Secret and of `cloacina-tenant-env`, `b` those of its
       Secret only; the file is read-only, mode 0440, readable by the agent
       through `fsGroup`.
    5. A pool whose env Secret is missing and a pool whose file Secret is
       missing: each reports the Secret in `problems` and in the gauge
       `cloacina_pool_secret_missing`; no pod is in `CrashLoopBackOff`. The
       script prints the kubelet's waiting message and `FailedMount` event,
       and checks them against the server's parser. Creating the Secrets
       clears the problems.
  workflowsecrets
    7. The workflow secret `orders-db` (a Kubernetes Secret with a canary)
       is granted to package `wfsa`, not to `wfsb`; both declare it. The
       Secret is mounted in every pool at
       /var/run/cloacina/workflow-secrets/orders-db/, mode 0440, readable
       through `fsGroup`. `wfsa`'s task stores the SHA-256 of the value; it
       matches. `wfsb` is refused at dispatch, with an audit row
       `secret.refused`. The canary and its base64 form are in no process
       environment or argument list of the agent pod while the task runs, and
       not in the server and agent logs, the API answers, the audit rows or a
       `pg_dump` of the database. With the entry taken out of the file, the
       next run of `wfsa` gets no value.
  members
    8. Dex runs in the cluster, and the server logs in through it. A person
       listed in two tenants gets both at login (the email matched without
       case); a person in no tenant gets 403 `identity_not_mapped`; a person
       taken out of one tenant in the file gets only the other at the next
       login.
"""

from __future__ import annotations

import base64
import hashlib
import html
import html.parser
import http.client
import http.cookiejar
import json
import re
import secrets
import shutil
import socket
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

import build_jobs_e2e as bj

CHECKS = ("tenantsfile", "poolsecrets", "workflowsecrets", "members")

# Seconds between two reads of the file by the server (`tenants.pollSeconds`).
POLL_S = 10
TENANTS_CONFIG_MAP = "tenants-e2e"
TENANTS_KEY = "tenants.yaml"
AGENT_LABEL = "cloacina.managed=true"
AGENT_UID = 10001
AGENT_CONTAINER = "cloacina-agent"
WFS_FIXTURE = bj.FIXTURES / "workflow-secrets-py"
WORKFLOW_SECRETS_ROOT = "/var/run/cloacina/workflow-secrets"
POOL_SECRETS_ROOT = "/var/run/cloacina/secrets"
METRICS_PORT = 9090
# A small agent: the checks run up to six of them on one node.
SMALL = {"cpu_request": "50m", "memory_request": "64Mi", "memory_limit": "512Mi"}


def log(msg: str) -> None:
    bj.log(msg)


# ---------------------------------------------------------------------------
# The tenants file: chart values or a ConfigMap of the script
# ---------------------------------------------------------------------------


def file_text(items: list[dict], allow_empty: bool = False) -> str:
    """A tenants file. JSON is YAML, so the server reads it as it is."""
    doc: dict = {"apiVersion": "cloacina.io/v1", "kind": "Tenants"}
    if allow_empty:
        doc["allow_empty"] = True
    doc["tenants"] = items
    return json.dumps(doc, indent=2) + "\n"


def helm_values() -> dict:
    out = bj.run(["helm", "get", "values", bj.RELEASE, "-n", bj.NS, "-o", "json"]).stdout
    return json.loads(out) if out.strip() else {}


def helm_upgrade(values: dict, work: Path) -> float:
    """`helm upgrade --reuse-values -f` with `values`; the seconds it took."""
    path = work / f"values-{time.time_ns()}.json"
    path.write_text(json.dumps(values))
    start = time.time()
    bj.run(["helm", "upgrade", bj.RELEASE, str(bj.CHART), "-n", bj.NS, "--reuse-values",
            "-f", str(path), "--wait", "--timeout=8m"])
    return time.time() - start


class TenantsFile:
    """Writes the tenants file the way the install has it: in the chart values
    (`tenants.items`) or in the ConfigMap `tenants.existingConfigMap`."""

    def __init__(self, api: bj.Api, work: Path):
        self.api = api
        self.work = work
        tenants = helm_values().get("tenants") or {}
        self.config_map = tenants.get("existingConfigMap") or ""
        # The chart passes `--tenants-file` only when the file is on; turning
        # it on rolls the server pods.
        self.on = bool(self.config_map or tenants.get("items") or tenants.get("allowEmpty"))

    def write(self, items: list[dict], allow_empty: bool = False) -> None:
        if self.config_map:
            bj.kapply({"apiVersion": "v1", "kind": "ConfigMap",
                       "metadata": {"name": self.config_map, "namespace": bj.NS},
                       "data": {TENANTS_KEY: file_text(items, allow_empty)}})
            log(f"  kubectl apply ConfigMap {self.config_map}: tenants "
                f"{[t['name'] for t in items]}")
        else:
            old = bj.server_pods()
            took = helm_upgrade({"tenants": {"items": items, "allowEmpty": allow_empty,
                                             "pollSeconds": POLL_S}}, self.work)
            log(f"  helm upgrade tenants.items: tenants {[t['name'] for t in items]} "
                f"({took:.0f} s)")
            if not self.on:
                log("  the file was off: the server pods roll once")
                bj.wait_server_rolled(old)
                self.api.start()
                self.on = True

    def to_config_map(self, items: list[dict]) -> None:
        """Move the file into the ConfigMap of the script. The server pods
        roll: their volume changes."""
        bj.kapply({"apiVersion": "v1", "kind": "ConfigMap",
                   "metadata": {"name": TENANTS_CONFIG_MAP, "namespace": bj.NS},
                   "data": {TENANTS_KEY: file_text(items)}})
        old = bj.server_pods()
        helm_upgrade({"tenants": {"items": [], "allowEmpty": False,
                                  "existingConfigMap": TENANTS_CONFIG_MAP,
                                  "existingConfigMapKey": TENANTS_KEY,
                                  "pollSeconds": POLL_S}}, self.work)
        bj.wait_server_rolled(old)
        self.api.start()
        self.config_map = TENANTS_CONFIG_MAP
        log(f"  helm upgrade tenants.existingConfigMap={TENANTS_CONFIG_MAP}")

    def remove(self, api: bj.Api, tenants: list[str]) -> None:
        """Take every tenant out of the file, then delete `tenants`."""
        self.write([], allow_empty=True)
        wait_status(api, f"{tenants} undeclared", 300,
                    lambda s: all(declaration(s, t) == "undeclared" for t in tenants))
        for tenant in tenants:
            code, body = api.call("DELETE", f"/v1/tenants/{tenant}")
            if code // 100 != 2:
                raise bj.CheckFailed(f"DELETE /v1/tenants/{tenant}: HTTP {code}: {body}")
            log(f"  DELETE /v1/tenants/{tenant} (undeclared): HTTP {code}")


def status(api: bj.Api) -> dict:
    code, body = api.call("GET", "/v1/tenants-file")
    if code != 200 or not isinstance(body, dict):
        raise bj.CheckFailed(f"GET /v1/tenants-file: HTTP {code}: {body}")
    return body


def declaration(st: dict, tenant: str, pool: str | None = None) -> str:
    for d in st.get("declarations") or []:
        if d.get("tenant_id") == tenant and d.get("pool") == pool:
            return d.get("status", "")
    return ""


def wait_status(api: bj.Api, what: str, timeout_s: float, probe) -> dict:
    def ready():
        st = status(api)
        return st if st.get("outcome") == "applied" and probe(st) else None
    try:
        return bj.wait_until(f"the tenants file: {what}", timeout_s, ready, 2)
    except bj.CheckFailed:
        log(f"  GET /v1/tenants-file: {json.dumps(status(api))}")
        raise


def tenant_row(api: bj.Api, tenant: str) -> dict:
    code, body = api.call("GET", "/v1/tenants")
    if code != 200:
        raise bj.CheckFailed(f"GET /v1/tenants: HTTP {code}: {body}")
    for row in body.get("items") or []:
        if row.get("name") == tenant:
            return row
    return {}


def pool_info(api: bj.Api, tenant: str, pool: str) -> dict:
    code, body = api.call("GET", f"/v1/tenants/{tenant}/pools/{pool}")
    if code != 200 or not isinstance(body, dict):
        raise bj.CheckFailed(f"GET pool {tenant}/{pool}: HTTP {code}: {body}")
    return body


# ---------------------------------------------------------------------------
# The cluster
# ---------------------------------------------------------------------------


def deployment_name(pool: str) -> str:
    return "cloacina-agent" if pool == "default" else f"cloacina-agent-{pool}"


def wait_namespace(namespace: str) -> None:
    bj.wait_until(f"namespace {namespace}", 180,
                  lambda: bj.kubectl("get", "ns", namespace, "--ignore-not-found").strip(), 2)


def wait_pool_ready(tenant: str, pool: str, timeout_s: int = 300) -> None:
    ns = bj.tenant_ns(tenant)
    name = deployment_name(pool)
    bj.wait_until(f"Deployment {name} in {ns}", 180,
                  lambda: bj.kubectl("get", "deployment", name, "-n", ns,
                                     "--ignore-not-found").strip(), 2)
    bj.kubectl("rollout", "status", f"deployment/{name}", "-n", ns,
               f"--timeout={timeout_s}s")


def agent_memory_limit(tenant: str, pool: str) -> str:
    dep = bj.kjson("get", "deployment", deployment_name(pool), "-n", bj.tenant_ns(tenant))
    for c in dep["spec"]["template"]["spec"]["containers"]:
        if c["name"] == AGENT_CONTAINER:
            return ((c.get("resources") or {}).get("limits") or {}).get("memory", "")
    return ""


def server_identity() -> dict[str, tuple[str, int]]:
    """Each server pod: its UID and the sum of its restart counts."""
    pods = bj.kjson("get", "pods", "-n", bj.NS, "-l", bj.SERVER_PODS)["items"]
    return {
        p["metadata"]["name"]: (
            p["metadata"]["uid"],
            sum(s.get("restartCount", 0) for s in (p["status"].get("containerStatuses") or [])),
        )
        for p in pods if not p["metadata"].get("deletionTimestamp")
    }


def pool_pods(tenant: str, pool: str) -> list[dict]:
    """The pods of the pool, by the selector of its Deployment: the pool
    `default` has no `cloacina.pool` label."""
    ns = bj.tenant_ns(tenant)
    dep = bj.kjson("get", "deployment", deployment_name(pool), "-n", ns)
    labels = dep["spec"]["selector"]["matchLabels"]
    selector = ",".join(f"{k}={v}" for k, v in sorted(labels.items()))
    return bj.kjson("get", "pods", "-n", ns, "-l", selector)["items"]


def running_pod(tenant: str, pool: str) -> str:
    def find():
        for p in pool_pods(tenant, pool):
            if (p["status"].get("phase") == "Running"
                    and not p["metadata"].get("deletionTimestamp")):
                return p["metadata"]["name"]
        return None
    return bj.wait_until(f"a running pod of {tenant}/{pool}", 300, find, 2)


def kexec(tenant: str, pod: str, script: str, check: bool = True) -> subprocess.CompletedProcess:
    return bj.run(["kubectl", "exec", "-n", bj.tenant_ns(tenant), pod, "-c", AGENT_CONTAINER, "--",
                   "sh", "-c", script], check=check)


def secret_object(namespace: str, name: str, data: dict[str, str]) -> dict:
    """A Secret; the values go to `kubectl apply` on stdin, never as an
    argument."""
    return {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": {"name": name, "namespace": namespace},
            "data": {k: base64.b64encode(v.encode()).decode() for k, v in data.items()}}


def metrics_text(port: int) -> str:
    pod = bj.server_pods()[0]
    proc = subprocess.Popen(["kubectl", "port-forward", "-n", bj.NS, pod,
                             f"{port}:{METRICS_PORT}"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        def read():
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/metrics", timeout=5) as r:
                    return r.read().decode()
            except Exception:
                return None
        return bj.wait_until("the server's /metrics through a port-forward", 60, read, 1)
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def gauge(text: str, tenant: str, pool: str) -> str | None:
    for line in text.splitlines():
        if (line.startswith("cloacina_pool_secret_missing{") and f'tenant="{tenant}"' in line
                and f'pool="{pool}"' in line):
            return line.rsplit(" ", 1)[-1]
    return None


# The server's parser (crates/cloacina-server-fleet/src/actuator/kubernetes.rs,
# `missing_secret_in`), in Python, for the kubelet messages the checks see.
def missing_secret_in(message: str) -> str | None:
    end = message.find('" not found')
    if end < 0:
        return None
    start = message.rfind('secret "', 0, end)
    if start < 0:
        return None
    name = message[start + len('secret "'):end]
    return name if name and '"' not in name else None


# ---------------------------------------------------------------------------
# tenantsfile: 1, 2, 3, 6
# ---------------------------------------------------------------------------


def wait_memory_limit(tenant: str, pool: str, want: str, start: float) -> float:
    bj.wait_until(f"memory limit {want} on {tenant}/{pool}", 600,
                  lambda: agent_memory_limit(tenant, pool) == want, 1)
    return time.time() - start


def check_tenants_file(api: bj.Api, ctl: bj.Ctl, work: Path, results: dict) -> None:
    tf = TenantsFile(api, work)
    if tf.config_map:
        raise bj.CheckFailed("tenantsfile starts from the chart values; the install has "
                             f"tenants.existingConfigMap={tf.config_map}")

    def items(memory: str, with_b: bool = True) -> list[dict]:
        out = [{"name": "tfa", "pools": {"a": {**SMALL, "max_agents": 1,
                                                "memory_limit": memory}}}]
        if with_b:
            out.append({"name": "tfb", "pools": {"x": {**SMALL, "max_agents": 1}}})
        return out

    # 1. Two tenants from the values.
    tf.write(items("512Mi"))
    st = wait_status(api, "tfa and tfb declared", 300, lambda s: all(
        declaration(s, t) == "declared" and declaration(s, t, p) == "declared"
        for t, p in (("tfa", "a"), ("tfb", "x"))))
    for tenant in ("tfa", "tfb"):
        row = tenant_row(api, tenant)
        if row.get("managed_by") != "file":
            raise bj.CheckFailed(f"GET /v1/tenants: {tenant} is {row}, expected managed_by file")
    wait_pool_ready("tfa", "a")
    wait_pool_ready("tfb", "x")
    proc = bj.run([str(ctl.binary), "--home", str(ctl.home), "--server", api.base,
                   "--api-key", f"file:{api.key_file}", "tenant", "pool", "set", "tfa", "a",
                   "--agents", "1", "--max-concurrency", "2"], check=False)
    said = (proc.stdout + proc.stderr).strip()
    if proc.returncode == 0 or "declared in the tenants file" not in said:
        raise bj.CheckFailed(f"cloacinactl tenant pool set tfa a: exit {proc.returncode}: {said}")
    code, body = api.call("PUT", "/v1/tenants/tfa/pools/a", {"max_agents": 1})
    if code != 409 or (body or {}).get("code") != "declared_in_tenants_file":
        raise bj.CheckFailed(f"PUT /v1/tenants/tfa/pools/a: HTTP {code}: {body}")
    results["1 tenants from values"] = (
        f"tfa, tfb managed_by file; GET /v1/tenants-file outcome {st['outcome']}, "
        f"{len(st.get('declarations') or [])} declarations; cloacinactl tenant pool set "
        f"tfa a: exit {proc.returncode}, '{said.splitlines()[-1][:160]}'; "
        f"PUT pools/a: 409 declared_in_tenants_file")
    log(f"PASS [1] {results['1 tenants from values']}")

    # 2. A values change reaches the agent Deployment; the server stays.
    before = server_identity()
    start = time.time()
    tf.write(items("640Mi"))
    delay = wait_memory_limit("tfa", "a", "640Mi", start)
    after = server_identity()
    if after != before:
        raise bj.CheckFailed(f"the server pods changed: {before} -> {after}")
    wait_pool_ready("tfa", "a")
    results["2 values change"] = (
        f"memory_limit 512Mi -> 640Mi: Deployment cloacina-agent-a changed {delay:.0f} s "
        f"after the helm upgrade started (poll {POLL_S} s); server pods {sorted(before)} "
        f"kept their UID and restart count")
    log(f"PASS [2] {results['2 values change']}")

    # 3. The same from a ConfigMap of the script.
    tf.to_config_map(items("640Mi"))
    wait_status(api, "read from the ConfigMap", 300,
                lambda s: (s.get("path") or "").endswith(TENANTS_KEY)
                and declaration(s, "tfa", "a") == "declared")
    before = server_identity()
    start = time.time()
    tf.write(items("768Mi"))
    delay_cm = wait_memory_limit("tfa", "a", "768Mi", start)
    after = server_identity()
    if after != before:
        raise bj.CheckFailed(f"the server pods changed: {before} -> {after}")
    wait_pool_ready("tfa", "a")
    results["3 existingConfigMap"] = (
        f"ConfigMap {TENANTS_CONFIG_MAP}, memory_limit 640Mi -> 768Mi by kubectl apply: "
        f"Deployment changed {delay_cm:.0f} s after the apply; server pods kept their UID "
        f"and restart count")
    log(f"PASS [3] {results['3 existingConfigMap']}")

    # 6. tfb out of the file: listed, undeclared, its agent runs.
    tf.write(items("768Mi", with_b=False))
    st = wait_status(api, "tfb undeclared", 300,
                     lambda s: declaration(s, "tfb") == "undeclared")
    row = tenant_row(api, "tfb")
    if row.get("managed_by") != "api" or not row.get("undeclared_at"):
        raise bj.CheckFailed(f"GET /v1/tenants: tfb is {row}")
    time.sleep(2 * bj.TICK_S)
    dep = bj.kjson("get", "deployment", "cloacina-agent-x", "-n", bj.tenant_ns("tfb"))
    ready = (dep.get("status") or {}).get("readyReplicas") or 0
    info = pool_info(api, "tfb", "x")
    if ready < 1 or (info.get("live_agents") or 0) < 1:
        raise bj.CheckFailed(f"tfb/x: readyReplicas {ready}, pool {info}")
    warned = bj.log_has("tenant no longer declared", "tfb")
    results["6 tenant removed"] = (
        f"tfb: managed_by api, undeclared_at {row['undeclared_at']}; declaration "
        f"{declaration(st, 'tfb')}; pool x readyReplicas {ready}, live_agents "
        f"{info.get('live_agents')}; server log lines 'tenant no longer declared': "
        f"{len(warned)}")
    log(f"PASS [6] {results['6 tenant removed']}")

    tf.remove(api, ["tfa", "tfb"])


# ---------------------------------------------------------------------------
# poolsecrets: 4, 5
# ---------------------------------------------------------------------------

ENV_NAMES_SCRIPT = "env | cut -d= -f1 | sort"


def env_names(tenant: str, pool: str) -> set[str]:
    return set(kexec(tenant, running_pod(tenant, pool), ENV_NAMES_SCRIPT).stdout.split())


def file_facts(tenant: str, pod: str, path: str) -> dict:
    """Mode, owner group, and read and write tries of `path` as the agent."""
    script = (
        f"set -e; f='{path}'; "
        "echo mode=$(stat -L -c %a \"$f\"); echo gid=$(stat -L -c %g \"$f\"); "
        "echo uid=$(id -u); echo groups=\"$(id -G)\"; "
        "if cat \"$f\" >/dev/null 2>&1; then echo read=yes; else echo read=no; fi; "
        "if (echo x >> \"$f\") 2>/dev/null; then echo write=yes; else echo write=no; fi; "
        "d=$(dirname \"$f\"); if touch \"$d/t1520-probe\" 2>/dev/null; "
        "then echo create=yes; else echo create=no; fi"
    )
    out = kexec(tenant, pod, script).stdout
    return dict(line.split("=", 1) for line in out.splitlines() if "=" in line)


def check_file(facts: dict, what: str) -> str:
    groups = facts.get("groups", "").split()
    if (facts.get("mode") != "440" or facts.get("read") != "yes" or facts.get("write") != "no"
            or facts.get("create") != "no" or facts.get("gid") not in groups
            or facts.get("uid") != str(AGENT_UID)):
        raise bj.CheckFailed(f"{what}: {facts}")
    return (f"mode {facts['mode']}, group {facts['gid']} (agent uid {facts['uid']}, "
            f"groups {facts['groups']}), read yes, write no")


def check_pool_secrets(api: bj.Api, work: Path, port: int, results: dict) -> None:
    tf = TenantsFile(api, work)
    tenant, ns = "tps", bj.tenant_ns("tps")
    base = {"a": {**SMALL, "max_agents": 1, "secret_env": ["ps-sa"],
                  "secret_files": [{"secret": "ps-sa-files"}]},
            "b": {**SMALL, "max_agents": 1, "tenant_env": False, "secret_env": ["ps-sb"]}}

    # 4. The Secrets of two pools.
    tf.write([{"name": tenant, "pools": base}])
    wait_status(api, "tps declared", 300, lambda s: declaration(s, tenant, "b") == "declared")
    wait_namespace(ns)
    bj.kapply(secret_object(ns, "cloacina-tenant-env", {"T1520_TENANT": "tenant-env"}),
              secret_object(ns, "ps-sa", {"T1520_POOL_A": "pool-a"}),
              secret_object(ns, "ps-sa-files", {"cert.pem": "pool-a-file"}),
              secret_object(ns, "ps-sb", {"T1520_POOL_B": "pool-b"}))
    wait_pool_ready(tenant, "a")
    wait_pool_ready(tenant, "b")
    env_a, env_b = env_names(tenant, "a"), env_names(tenant, "b")
    if not {"T1520_TENANT", "T1520_POOL_A"} <= env_a or "T1520_POOL_B" in env_a:
        raise bj.CheckFailed(f"pool a env names: {sorted(n for n in env_a if 'T1520' in n)}")
    if "T1520_POOL_B" not in env_b or env_b & {"T1520_TENANT", "T1520_POOL_A"}:
        raise bj.CheckFailed(f"pool b env names: {sorted(n for n in env_b if 'T1520' in n)}")
    path = f"{POOL_SECRETS_ROOT}/ps-sa-files/cert.pem"
    file_a = check_file(file_facts(tenant, running_pod(tenant, "a"), path), f"a: {path}")
    if kexec(tenant, running_pod(tenant, "b"), f"test -e {POOL_SECRETS_ROOT}/ps-sa-files",
             check=False).returncode == 0:
        raise bj.CheckFailed("pool b mounts the file Secret of pool a")
    results["4 pool Secrets"] = (
        f"a env: T1520_TENANT (cloacina-tenant-env), T1520_POOL_A (ps-sa); b env: "
        f"T1520_POOL_B (ps-sb) only; {path} in a: {file_a}; not in b")
    log(f"PASS [4] {results['4 pool Secrets']}")

    # 5. A missing env Secret and a missing file Secret.
    missing = {"menv": {**SMALL, "max_agents": 1, "secret_env": ["ps-missing-env"]},
               "mfile": {**SMALL, "max_agents": 1,
                         "secret_files": [{"secret": "ps-missing-file"}]}}
    tf.write([{"name": tenant, "pools": {**base, **missing}}])
    wait_status(api, "menv and mfile declared", 300,
                lambda s: declaration(s, tenant, "mfile") == "declared")

    def problems_of(pool: str) -> list[str]:
        return pool_info(api, tenant, pool).get("problems") or []

    want = {"menv": "ps-missing-env", "mfile": "ps-missing-file"}
    seen: dict[str, list[str]] = {}
    for pool, secret in want.items():
        seen[pool] = bj.wait_until(
            f"{tenant}/{pool} reports {secret}", 300,
            lambda pool=pool, secret=secret: [p for p in problems_of(pool)
                                              if f"secret '{secret}' not found" in p], 3)
        log(f"  {tenant}/{pool} problems: {seen[pool]}")

    # The kubelet's own words.
    env_pod = pool_pods(tenant, "menv")[0]
    waiting = [((s.get("state") or {}).get("waiting") or {})
               for s in env_pod["status"].get("containerStatuses") or []]
    waiting = [w for w in waiting if w]
    events = [e for e in bj.kjson("get", "events", "-n", ns, "--field-selector",
                                  "reason=FailedMount")["items"]
              if e["involvedObject"].get("name", "").startswith("cloacina-agent-mfile-")]
    log(f"  kubelet waiting state (menv): {json.dumps(waiting)}")
    log(f"  kubelet FailedMount events (mfile): "
        f"{json.dumps(sorted({e['message'] for e in events}))}")
    env_messages = [w.get("message", "") for w in waiting
                    if w.get("reason") == "CreateContainerConfigError"]
    if not env_messages or any(missing_secret_in(m) != "ps-missing-env" for m in env_messages):
        raise bj.CheckFailed(f"menv: waiting {waiting}; the parser does not read it")
    if not events or any(missing_secret_in(e["message"]) != "ps-missing-file" for e in events):
        raise bj.CheckFailed(f"mfile: FailedMount {[e['message'] for e in events]}; "
                             "the parser does not read it")
    time.sleep(30)
    states = []
    for pool in ("menv", "mfile"):
        for pod in pool_pods(tenant, pool):
            for s in pod["status"].get("containerStatuses") or [{}]:
                reason = ((s.get("state") or {}).get("waiting") or {}).get("reason", "")
                states.append((pool, pod["status"].get("phase"), reason,
                               s.get("restartCount", 0)))
    if any(r == "CrashLoopBackOff" or n > 0 for _, _, r, n in states):
        raise bj.CheckFailed(f"a pod crash loops: {states}")
    text = metrics_text(port + 1)
    gauges = {pool: gauge(text, tenant, pool) for pool in ("menv", "mfile", "a")}
    if gauges["menv"] != "1" or gauges["mfile"] != "1" or gauges["a"] not in ("0", None):
        raise bj.CheckFailed(f"gauge cloacina_pool_secret_missing: {gauges}")

    bj.kapply(secret_object(ns, "ps-missing-env", {"T1520_LATE": "late"}),
              secret_object(ns, "ps-missing-file", {"late.txt": "late"}))
    start = time.time()
    for pool in want:
        wait_pool_ready(tenant, pool)
        bj.wait_until(f"{tenant}/{pool} problems clear", 300,
                      lambda pool=pool: not problems_of(pool), 3)
    cleared = time.time() - start
    # The gauge changes on the server's own tick, after the problems clear.
    after: dict = {}

    def gauges_clear():
        text = metrics_text(port + 1)
        after.update({pool: gauge(text, tenant, pool) for pool in want})
        return all(v == "0" for v in after.values())
    try:
        bj.wait_until("gauge cloacina_pool_secret_missing back to 0", 180, gauges_clear, 5)
    except bj.CheckFailed:
        raise bj.CheckFailed(f"gauge after the Secrets: {after}")
    results["5 missing Secret"] = (
        f"menv waiting {env_messages[0]!r} (CreateContainerConfigError); mfile FailedMount "
        f"{events[0]['message']!r}; problems name each Secret; gauge 1/1; pods "
        f"{sorted(set(states))}, no CrashLoopBackOff; Secrets created: pods ready and "
        f"problems clear in {cleared:.0f} s, gauge 0/0")
    log(f"PASS [5] {results['5 missing Secret']}")

    tf.remove(api, [tenant])


# ---------------------------------------------------------------------------
# workflowsecrets: 7
# ---------------------------------------------------------------------------


def pack_named(packer: bj.Packer, name: str) -> Path:
    module = name.replace("-", "_")
    src = packer.work / "src" / name
    shutil.copytree(WFS_FIXTURE, src)
    (src / "workflow" / "workflow_secrets_py").rename(src / "workflow" / module)
    manifest = src / "package.toml"
    manifest.write_text(manifest.read_text()
                        .replace('"workflow-secrets-py"', f'"{name}"')
                        .replace("workflow_secrets_py", module))
    return packer.pack(src, name)


# A run binds the workflow secret that the package declares, as for a stored
# secret (docs: how-to/workflows/use-secrets, "Workflow secrets of the
# tenants file").
BIND_ORDERS_DB = {"orders-db": {"$secret": "orders-db"}}


def execute(api: bj.Api, tenant: str, workflow: str, context: dict | None = None) -> str:
    code, body = api.call("POST", f"/v1/tenants/{tenant}/workflows/{workflow}/execute",
                          {"context": context or {}})
    if code // 100 != 2:
        raise bj.CheckFailed(f"execute {workflow}: HTTP {code}: {body}")
    return body["execution_id"]


def execution_status(api: bj.Api, tenant: str, exec_id: str) -> str:
    code, body = api.call("GET", f"/v1/tenants/{tenant}/executions/{exec_id}")
    return (body or {}).get("status", "") if code == 200 else ""


def wait_execution(api: bj.Api, tenant: str, exec_id: str, timeout_s: float = 600) -> str:
    return bj.wait_until(
        f"execution {exec_id} ends", timeout_s,
        lambda: (lambda s: s if s.lower() in ("completed", "failed", "cancelled") else None)(
            execution_status(api, tenant, exec_id)), 2)


def find_key(value, key: str):
    if isinstance(value, dict):
        if key in value:
            return value[key]
        value = list(value.values())
    if isinstance(value, list):
        for item in value:
            found = find_key(item, key)
            if found is not None:
                return found
    return None


def execution_answers(api: bj.Api, tenant: str, exec_id: str) -> list[str]:
    """The API answers about one execution, as text."""
    out = []
    for path in ("", "/context", "/events", "/tasks"):
        code, body = api.call("GET", f"/v1/tenants/{tenant}/executions/{exec_id}{path}")
        out.append(json.dumps(body))
        if path == "/tasks" and code == 200:
            for task in body.get("tasks") or []:
                task_id = task.get("id")
                if task_id:
                    _, output = api.call(
                        "GET", f"/v1/tenants/{tenant}/executions/{exec_id}/tasks/{task_id}/output")
                    out.append(json.dumps(output))
    return out


def process_scan(tenant: str, pod: str) -> tuple[str, int]:
    """The environment and the arguments of every process of the agent
    container, as text, and the number of processes."""
    script = ("n=0; for p in /proc/[0-9]*; do n=$((n+1)); "
              "tr '\\0' '\\n' < $p/environ 2>/dev/null; tr '\\0' ' ' < $p/cmdline 2>/dev/null; "
              "echo; done; echo processes=$n")
    out = kexec(tenant, pod, script).stdout
    count = int(re.findall(r"processes=(\d+)", out)[-1])
    return out, count


def pg_dump() -> str:
    pods = bj.kjson("get", "pods", "-n", bj.NS, "-l",
                    f"app.kubernetes.io/instance={bj.RELEASE},"
                    "app.kubernetes.io/name=postgresql")["items"]
    if not pods:
        raise bj.CheckFailed("no bundled Postgres pod for pg_dump")
    pod = pods[0]["metadata"]["name"]
    return bj.run(["kubectl", "exec", "-n", bj.NS, pod, "--", "sh", "-c",
                   'PGPASSWORD="${POSTGRES_PASSWORD}" pg_dump -h 127.0.0.1 '
                   '-U "${POSTGRES_USER:-cloacina}" "${POSTGRES_DB:-cloacina}"']).stdout


def check_workflow_secrets(api: bj.Api, packer: bj.Packer, work: Path, results: dict) -> None:
    tf = TenantsFile(api, work)
    tenant, ns = "tws", bj.tenant_ns("tws")
    canary = "t1520-canary-" + secrets.token_hex(16)
    forms = [canary, base64.b64encode(canary.encode()).decode()]
    digest = hashlib.sha256(canary.encode()).hexdigest()
    entry = {"name": "orders-db", "secret": "tws-orders-db", "packages": ["wfsa"]}
    pools = {"default": dict(SMALL), "a": {**SMALL, "max_agents": 1}}

    def items(with_entry: bool) -> list[dict]:
        t = {"name": tenant, "max_agents": 1, "pools": pools}
        if with_entry:
            t["workflow_secrets"] = [entry]
        return [t]

    tf.write(items(True))
    wait_status(api, "tws declared", 300, lambda s: declaration(s, tenant, "a") == "declared")
    wait_namespace(ns)
    bj.kapply(secret_object(ns, "tws-orders-db", {"password": canary}))
    code, body = api.call("POST", f"/v1/tenants/{tenant}/fleet/provision")
    if code != 200:
        raise bj.CheckFailed(f"provision {tenant}: HTTP {code}: {body}")
    mounts = []
    for pool in ("default", "a"):
        wait_pool_ready(tenant, pool)
        path = f"{WORKFLOW_SECRETS_ROOT}/orders-db/password"
        mounts.append(f"{pool}: " + check_file(
            file_facts(tenant, running_pod(tenant, pool), path), f"{pool}: {path}"))
    code, listing = api.call("GET", f"/v1/tenants/{tenant}/secrets")
    listed = [s for s in (listing or {}).get("items", []) if s.get("name") == "orders-db"]
    if code != 200 or not listed or listed[0].get("kind") != "kubernetes":
        raise bj.CheckFailed(f"GET secrets: HTTP {code}: {listing}")

    for name in ("wfsa", "wfsb"):
        api.upload(tenant, pack_named(packer, name))
    bj.wait_rows(api, tenant, ["wfsa", "wfsb"], 1200)

    # A: granted. Read the processes of the agent while the task waits.
    agent = running_pod(tenant, "default")
    _, idle = process_scan(tenant, agent)
    exec_a = execute(api, tenant, "wfsa", {**BIND_ORDERS_DB, "hold_seconds": 40})
    busiest, scans = idle, 0
    deadline = time.time() + 120
    while time.time() < deadline:
        text, count = process_scan(tenant, agent)
        scans += 1
        if any(f in text for f in forms):
            raise bj.CheckFailed(f"the canary is in a process environment or argument list "
                                 f"of {agent}")
        busiest = max(busiest, count)
        if execution_status(api, tenant, exec_a).lower() in ("completed", "failed", "cancelled"):
            break
        time.sleep(3)
    end_a = wait_execution(api, tenant, exec_a)
    answers_a = execution_answers(api, tenant, exec_a)
    got = None
    for answer in answers_a:
        got = got or find_key(json.loads(answer), "orders_db_sha256")
    if end_a.lower() != "completed" or got != digest:
        raise bj.CheckFailed(f"wfsa: {end_a}, orders_db_sha256 {got!r}, want {digest}")
    if busiest <= idle:
        raise bj.CheckFailed(f"no worker process seen in {agent}: {idle} idle, {busiest} busy")

    # B: refused at dispatch.
    exec_b = execute(api, tenant, "wfsb", BIND_ORDERS_DB)
    end_b = wait_execution(api, tenant, exec_b)
    answers_b = execution_answers(api, tenant, exec_b)
    code, audit = api.call("GET", f"/v1/tenants/{tenant}/audit?action=secret.refused")
    refused = [r for r in (audit or {}).get("items", []) if "wfsb" in json.dumps(r)]
    if end_b.lower() != "failed" or not refused:
        raise bj.CheckFailed(f"wfsb: {end_b}; audit secret.refused: {audit}")
    if find_key([json.loads(a) for a in answers_b], "orders_db_sha256"):
        raise bj.CheckFailed("wfsb has a hash in its context")

    # The canary nowhere.
    places = {
        "server log": bj.server_log(),
        "agent logs": bj.kubectl("logs", "-n", ns, "-l", AGENT_LABEL, "--tail=-1",
                                 "--prefix", "--all-containers", check=False),
        "API answers of the runs": "\n".join(answers_a + answers_b),
        "GET secrets": json.dumps(listing),
        "audit rows": json.dumps(api.call("GET", f"/v1/tenants/{tenant}/audit")[1])
        + json.dumps(api.call("GET", "/v1/audit")[1]),
        "pg_dump": pg_dump(),
    }
    leaks = [where for where, text in places.items() if any(f in text for f in forms)]
    if leaks:
        raise bj.CheckFailed(f"the canary is in: {leaks}")
    if digest not in places["pg_dump"]:
        raise bj.CheckFailed("the hash of wfsa's context is not in the pg_dump: the dump "
                             "does not hold the tenant schema")

    # The entry out of the file: A gets no value.
    tf.write(items(False))
    bj.wait_until("orders-db leaves GET secrets", 300, lambda: not [
        s for s in (api.call("GET", f"/v1/tenants/{tenant}/secrets")[1] or {}).get("items", [])
        if s.get("name") == "orders-db"], 3)
    exec_a2 = execute(api, tenant, "wfsa", BIND_ORDERS_DB)
    end_a2 = wait_execution(api, tenant, exec_a2)
    if end_a2.lower() != "failed" or find_key(
            [json.loads(a) for a in execution_answers(api, tenant, exec_a2)], "orders_db_sha256"):
        raise bj.CheckFailed(f"wfsa after the entry left the file: {end_a2}")

    results["7 workflow secrets"] = (
        f"mounted {WORKFLOW_SECRETS_ROOT}/orders-db/ in "
        f"[{'; '.join(mounts)}]; GET secrets kind kubernetes; wfsa {end_a}, hash matches; "
        f"wfsb {end_b}, {len(refused)} audit row(s) secret.refused; {scans} scans of "
        f"{agent} ({idle} processes idle, {busiest} busy): no canary; canary and base64 "
        f"in none of {sorted(places)}; entry removed: wfsa {end_a2}, no hash")
    log(f"PASS [7] {results['7 workflow secrets']}")

    tf.remove(api, [tenant])


# ---------------------------------------------------------------------------
# members: 8
# ---------------------------------------------------------------------------

DEX_NS = "build-jobs-dex"
DEX_IMAGE = "dexidp/dex:v2.41.1"
DEX_ISSUER = f"http://dex.{DEX_NS}.svc.cluster.local:5556/dex"
SERVER_HOST = f"{bj.RELEASE}-cloacina-server.{bj.NS}.svc.cluster.local"
SERVER_URL = f"http://{SERVER_HOST}:8080"
OIDC_SECRET = "build-jobs-e2e-oidc"
# The test password `password` of .angreal/dex-config.yaml (bcrypt).
DEX_HASH = "$2a$10$zEaz7.DwEsJjPejavjSdx.1C0ypz6X8FO9ujZmliC0iIMvL.pEE02"
MEMBER, STRANGER = "robin@example.com", "sam@example.com"


class MappedConnection(http.client.HTTPConnection):
    """An HTTP connection that reaches a cluster host through a local
    port-forward; the Host header keeps the cluster name."""

    routes: dict[tuple[str, int], int] = {}

    def connect(self):
        port = self.routes.get((self.host, self.port))
        if port is None:
            raise OSError(f"no port-forward for {self.host}:{self.port}")
        self.sock = socket.create_connection(("127.0.0.1", port), self.timeout)


class MappedHandler(urllib.request.HTTPHandler):
    def http_open(self, req):
        return self.do_open(MappedConnection, req)


class LoginForm(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.action = None

    def handle_starttag(self, tag, attrs):
        if tag == "form" and self.action is None:
            self.action = dict(attrs).get("action")


def deploy_dex(client_secret: str) -> None:
    config = {
        "issuer": DEX_ISSUER,
        "storage": {"type": "memory"},
        "web": {"http": "0.0.0.0:5556"},
        "staticClients": [{"id": "cloacina", "name": "Cloacina", "secret": client_secret,
                           "redirectURIs": [f"{SERVER_URL}/v1/auth/callback"]}],
        "enablePasswordDB": True,
        "staticPasswords": [
            {"email": email, "hash": DEX_HASH, "username": email.split("@")[0],
             "userID": f"{email.split('@')[0]}-uid"} for email in (MEMBER, STRANGER)],
        "oauth2": {"skipApprovalScreen": True},
    }
    labels = {"app": "dex"}
    bj.kapply(
        {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": DEX_NS}},
        {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
         "metadata": {"name": "dex-config", "namespace": DEX_NS},
         "data": {"config.yaml": base64.b64encode(json.dumps(config).encode()).decode()}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": "dex", "namespace": DEX_NS},
         "spec": {"replicas": 1, "selector": {"matchLabels": labels},
                  "template": {"metadata": {"labels": labels}, "spec": {
                      "containers": [{"name": "dex", "image": DEX_IMAGE,
                                      "command": ["dex", "serve", "/etc/dex/config.yaml"],
                                      "ports": [{"containerPort": 5556}],
                                      "readinessProbe": {"httpGet": {
                                          "path": "/dex/.well-known/openid-configuration",
                                          "port": 5556}},
                                      "volumeMounts": [{"name": "config",
                                                        "mountPath": "/etc/dex"}]}],
                      "volumes": [{"name": "config",
                                   "secret": {"secretName": "dex-config"}}]}}}},
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": "dex", "namespace": DEX_NS},
         "spec": {"selector": labels, "ports": [{"port": 5556, "targetPort": 5556}]}},
    )
    bj.kubectl("rollout", "status", "deployment/dex", "-n", DEX_NS, "--timeout=5m")


def server_env(with_oidc: bool) -> list[dict]:
    env = [e for e in ((helm_values().get("server") or {}).get("extraEnv") or [])
           if not e.get("name", "").startswith("CLOACINA_OIDC_")]
    if with_oidc:
        env += [
            {"name": "CLOACINA_OIDC_ISSUER", "value": DEX_ISSUER},
            {"name": "CLOACINA_OIDC_CLIENT_ID", "value": "cloacina"},
            {"name": "CLOACINA_OIDC_REDIRECT_URI", "value": f"{SERVER_URL}/v1/auth/callback"},
            {"name": "CLOACINA_OIDC_CLIENT_SECRET",
             "valueFrom": {"secretKeyRef": {"name": OIDC_SECRET, "key": "client-secret"}}},
        ]
    return env


def set_server_env(api: bj.Api, work: Path, with_oidc: bool) -> None:
    old = bj.server_pods()
    helm_upgrade({"server": {"extraEnv": server_env(with_oidc)}}, work)
    bj.wait_server_rolled(old)
    api.start()


def oidc_login(api_port: int, dex_port: int, email: str) -> tuple[int, object]:
    """The browser login of `email` through Dex: the server's answer to the
    callback (status, body)."""
    MappedConnection.routes = {(SERVER_HOST, 8080): api_port,
                               (f"dex.{DEX_NS}.svc.cluster.local", 5556): dex_port}
    opener = urllib.request.build_opener(
        MappedHandler, urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
    with opener.open(f"{SERVER_URL}/v1/auth/oidc/login", timeout=30) as resp:
        page, url = resp.read().decode(), resp.geturl()
    form = LoginForm()
    form.feed(page)
    if not form.action:
        raise bj.CheckFailed(f"no login form at {url}")
    action = urllib.parse.urljoin(url, html.unescape(form.action))
    data = urllib.parse.urlencode({"login": email, "password": "password"}).encode()
    try:
        with opener.open(urllib.request.Request(action, data=data, method="POST"),
                         timeout=30) as resp:
            raw, code = resp.read().decode(), resp.status
    except urllib.error.HTTPError as exc:
        raw, code = exc.read().decode(), exc.code
    try:
        return code, json.loads(raw)
    except json.JSONDecodeError:
        return code, raw[:300]


def memberships(body) -> dict[str, str]:
    if not isinstance(body, list):
        return {}
    return {m.get("tenant"): m.get("role") for m in body}


def check_members(api: bj.Api, work: Path, port: int, results: dict) -> None:
    tf = TenantsFile(api, work)
    client_secret = secrets.token_hex(16)
    bj.kapply(secret_object(bj.NS, OIDC_SECRET, {"client-secret": client_secret}))
    deploy_dex(client_secret)
    set_server_env(api, work, True)
    dex_port = port + 2
    forward = subprocess.Popen(["kubectl", "port-forward", "-n", DEX_NS, "svc/dex",
                                f"{dex_port}:5556"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        both = [{"name": "tmb", "members": [{"email": MEMBER, "role": "admin"}]},
                {"name": "tmc", "members": [{"email": MEMBER.upper(), "role": "read"}]}]
        tf.write(both)
        wait_status(api, "tmb and tmc declared", 300,
                    lambda s: declaration(s, "tmb") == declaration(s, "tmc") == "declared")
        time.sleep(3)
        code, body = oidc_login(api.port, dex_port, MEMBER)
        got = memberships(body)
        if code != 200 or got != {"tmb": "admin", "tmc": "read"}:
            raise bj.CheckFailed(f"login of {MEMBER}: HTTP {code}: {got or body}")
        code_s, body_s = oidc_login(api.port, dex_port, STRANGER)
        if code_s != 403 or "identity_not_mapped" not in json.dumps(body_s):
            raise bj.CheckFailed(f"login of {STRANGER}: HTTP {code_s}: {body_s}")
        tf.write([both[0], {"name": "tmc", "pools": {}}])
        wait_status(api, "tmc without members", 300,
                    lambda s: declaration(s, "tmc") == "declared")
        later = bj.wait_until(f"{MEMBER} loses tmc at login", 120, lambda: (
            lambda r: r if r[0] == 200 and memberships(r[1]) == {"tmb": "admin"} else None)(
                oidc_login(api.port, dex_port, MEMBER)), 5)
        results["8 members"] = (
            f"Dex in the cluster ({DEX_IMAGE}); {MEMBER} (listed in upper case in tmc): "
            f"login gives {got}; {STRANGER}: HTTP {code_s} identity_not_mapped; out of tmc "
            f"in the file: login gives {memberships(later[1])}")
        log(f"PASS [8] {results['8 members']}")
    finally:
        forward.terminate()
        forward.wait(timeout=10)
    tf.remove(api, ["tmb", "tmc"])
    set_server_env(api, work, False)
    bj.kubectl("delete", "namespace", DEX_NS, "--wait=false")
    bj.kubectl("delete", "secret", OIDC_SECRET, "-n", bj.NS)


def run_check(name: str, api: bj.Api, packer: bj.Packer, cloacinactl: Path, port: int,
              results: dict) -> None:
    work = packer.work / f"tenants-{name}"
    work.mkdir(parents=True, exist_ok=True)
    if name == "tenantsfile":
        check_tenants_file(api, bj.Ctl(cloacinactl, packer.home, api), work, results)
    elif name == "poolsecrets":
        check_pool_secrets(api, work, port, results)
    elif name == "workflowsecrets":
        check_workflow_secrets(api, packer, work, results)
    elif name == "members":
        check_members(api, work, port, results)
    else:
        raise bj.CheckFailed(f"unknown check {name}")
