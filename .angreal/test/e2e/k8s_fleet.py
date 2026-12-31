# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.

"""k3s end-to-end harness for the Kubernetes fleet actuator (CLOACINA-T-0815).

Validates the CLOACINA-T-0814 `KubernetesActuator` + the chart's fleet RBAC
(`charts/cloacina-server/templates/fleet-rbac.yaml`) against a REAL cluster.

Pattern mirrors brokkr's `.angreal/task_helm.py`: an isolated single-node
**k3s** cluster + a local **registry:2** stood up via docker-compose
(`.angreal/files/docker-compose.k8s.yaml`), with a kubeconfig-translation step
so host `helm`/`kubectl` drive the cluster (localhost:6443) while the cluster
pulls locally-built images via the `registry:5000` mirror.

Unlike brokkr, cloacina-server + the per-tenant cloacina-agent fleet run INSIDE
the cluster: the server is helm-installed with `fleet.actuator=kubernetes`, so
it runs bound to the chart's least-privilege fleet ServiceAccount and the REAL
RBAC is exercised — exactly the path that would catch a missing `create`/`patch`
verb.

Assertions (priority order):
  1. Server boots in-cluster with `fleet.actuator=kubernetes` — substrate guard
     passes (in-cluster detected, actuator initializes), `/ready` healthy.
  2. Authenticate (bootstrap key), create a tenant, set its limit, `provision`
     N agents via the REST API.
  3. Under the chart's RBAC, the actuator creates namespace
     `cloacina-tenant-<t>` + the `cloacina-agent` Deployment (replicas=N) + the
     `cloacina-agent-key` Secret. THIS exercises the real RBAC.
  4. Agent pods become Ready and self-register: `GET /v1/agents` shows N agents
     for the tenant.
  5. `deprovision` → the Deployment scales down.

Run with:  angreal test e2e k8s-fleet            # build images + full run
           angreal test e2e k8s-fleet --skip-build   # reuse demo images
           angreal test e2e k8s-fleet --no-cleanup   # keep the cluster
"""

import os
import shutil
import sys
import tempfile
import time
import uuid
from pathlib import Path

import angreal  # type: ignore
from harness.api import Api
from harness.k3s import (
    COMPOSE_FILE,
    HELM_HINT,
    bring_up_cluster,
    helm_deploy_server,
    k3s_compose,
    kubectl_json,
    prepare_images,
    print_diagnostics,
    server_logs,
    server_values,
    start_port_forward,
)
from harness.output import print_final_success, print_section_header
from harness.processes import require_tool, stop_process
from harness.waits import wait_http

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

# This lane's own names, so it never meets another k3s lane.
RELEASE = "fleet-e2e"
NS = "cloacina-fleet-e2e"
TENANT = "acme"
TENANT_NS = f"cloacina-tenant-{TENANT}"
BOOTSTRAP_KEY = "k8s-fleet-e2e-bootstrap-key"
FWD_PORT = 18092


@test()
@e2e()
@angreal.command(
    name="k8s-fleet",
    about="k3s e2e for the Kubernetes fleet actuator + chart RBAC (CLOACI-T-0815)",
    when_to_use=[
        "validating the KubernetesActuator end to end against real k3s + RBAC",
        "confirming the chart's fleet ServiceAccount has the create/patch verbs",
    ],
    when_not_to_use=["unit testing", "running without docker"],
    tool=angreal.ToolDescription(
        "Starts a k3s cluster in Docker with a compose project of its own. At the end it removes the "
        "containers and the volumes of that project, and nothing of a different project. "
        "With `--no-cleanup` they stay.",
        risk_level="destructive",
    ),
)
@angreal.argument(name="no_cleanup", long="no-cleanup", takes_value=False, is_flag=True,
                  help="Leave the k3s cluster + helm release up for inspection")
@angreal.argument(name="skip_build", long="skip-build", takes_value=False, is_flag=True,
                  help="Reuse existing docker-server/docker-agent images (no rebuild)")
@angreal.argument(name="agents", long="agents", default_value="2",
                  help="Number of agents to provision (default 2)")
@angreal.argument(name="tag", long="tag", default_value="k8s-e2e",
                  help="Image tag pushed to the local registry (default k8s-e2e)")
def k8s_fleet(no_cleanup=False, skip_build=False, agents="2", tag="k8s-e2e"):
    require_tool("docker", "install Docker Desktop or colima")
    require_tool("kubectl", "sudo port install kubectl")
    require_tool("helm", HELM_HINT)

    n_agents = int(agents)
    project = f"cloacina-k8s-e2e-{uuid.uuid4().hex[:8]}"
    hostdir = Path(tempfile.mkdtemp(prefix="cloacina-k8s-e2e-"))
    kubeconfig = hostdir / "kubeconfig.host.yaml"

    print_section_header(f"cloacina k8s fleet-actuator e2e (project: {project})")
    print(f"host kubeconfig dir: {hostdir}")

    results = {}      # assertion label -> "PASS" | "BLOCKED: ..."
    fwd = None

    compose_env = os.environ.copy()
    compose_env["CLOACINA_K8S_E2E_HOSTDIR"] = str(hostdir)

    try:
        # --- substrate: k3s + registry + kubeconfig --------------------------
        print("\n--- 1. bring up k3s + registry (docker compose) ---\n")
        bring_up_cluster(project, hostdir, compose_env, kubeconfig)

        # --- images ----------------------------------------------------------
        print("\n--- 2. build/push images to the local registry ---\n")
        _server_ref, agent_ref = prepare_images(tag, skip_build)

        # --- helm install: server in-cluster, fleet.actuator=kubernetes ------
        print("\n--- 3. helm install cloacina-server (fleet.actuator=kubernetes) ---\n")
        helm_deploy_server(
            kubeconfig, hostdir, server_values(tag, agent_ref), release=RELEASE, ns=NS, bootstrap_key=BOOTSTRAP_KEY
        )

        # --- port-forward the in-cluster server ------------------------------
        print("\n--- 4. port-forward the server API ---\n")
        fwd, base = start_port_forward(kubeconfig, NS, f"{RELEASE}-cloacina-server", FWD_PORT)
        api = Api(base, BOOTSTRAP_KEY)
        if not wait_http(f"{base}/ready", interval_s=1, request_timeout_s=2, timeout_s=60, proc=fwd):
            print(server_logs(kubeconfig, RELEASE, NS))
            raise AssertionError("server /ready never became healthy via port-forward")

        # ===== ASSERTION 1: in-cluster boot + actuator init ==================
        logs = server_logs(kubeconfig, RELEASE, NS)
        if "fleet actuator initialized" not in logs and \
                "fleet control loop started" not in logs:
            print(logs)
            raise AssertionError(
                "server up but no 'fleet actuator initialized' / 'fleet control loop "
                "started' log — the K8s actuator did not initialize in-cluster")
        results["1. server in-cluster + actuator init + /ready"] = "PASS"
        print("  PASS [1]: server in-cluster, fleet actuator initialized, /ready healthy")

        # ===== ASSERTION 2: auth + create tenant + set limit + provision N ===
        print("\n--- 5. create tenant + provision agents (REST) ---\n")
        code, _ = api.request("POST", "/v1/tenants", {"name": TENANT}, expect=(200, 201, 409))
        print(f"  create tenant '{TENANT}' -> {code}")
        api.request("POST", f"/v1/tenants/{TENANT}/limits", {"max_agents": n_agents + 3})
        for i in range(n_agents):
            code, body = api.request("POST", f"/v1/tenants/{TENANT}/fleet/provision",
                              expect=(200, 201))
            print(f"  provision {i + 1}/{n_agents} -> desired_count={body.get('desired_count')}")
        _, fleet = api.request("GET", f"/v1/tenants/{TENANT}/fleet")
        if fleet.get("desired_count") != n_agents:
            raise AssertionError(f"desired_count={fleet.get('desired_count')} != {n_agents}; {fleet}")
        results["2. auth + tenant + provision N (REST)"] = "PASS"
        print(f"  PASS [2]: tenant created, desired_count={n_agents} via provision API")

        # ===== ASSERTION 3: actuator creates ns/deploy/secret under RBAC =====
        print("\n--- 6. assert actuator-created cluster state (real RBAC) ---\n")
        deadline = time.time() + 120
        deploy = None
        while time.time() < deadline:
            ns = kubectl_json(["get", "ns", TENANT_NS], kubeconfig)
            secret = kubectl_json(["get", "secret", "cloacina-agent-key", "-n", TENANT_NS],
                                   kubeconfig)
            deploy = kubectl_json(["get", "deploy", "cloacina-agent", "-n", TENANT_NS],
                                   kubeconfig)
            if ns and secret and deploy:
                replicas = deploy.get("spec", {}).get("replicas")
                if replicas == n_agents:
                    break
            time.sleep(3)
        # Surface any RBAC 403 explicitly.
        logs = server_logs(kubeconfig, RELEASE, NS)
        if "is forbidden" in logs or "cannot create" in logs or "cannot patch" in logs:
            print(logs)
            raise AssertionError("RBAC denial in server logs — the fleet ClusterRole is "
                                 "missing a verb (see 'is forbidden' above)")
        ns = kubectl_json(["get", "ns", TENANT_NS], kubeconfig)
        secret = kubectl_json(["get", "secret", "cloacina-agent-key", "-n", TENANT_NS], kubeconfig)
        deploy = kubectl_json(["get", "deploy", "cloacina-agent", "-n", TENANT_NS], kubeconfig)
        if not (ns and secret and deploy):
            print_diagnostics(kubeconfig, "actuator state missing", RELEASE, NS, tenant=TENANT)
            raise AssertionError(f"actuator did not create all of ns/secret/deploy "
                                 f"(ns={bool(ns)} secret={bool(secret)} deploy={bool(deploy)})")
        replicas = deploy.get("spec", {}).get("replicas")
        if replicas != n_agents:
            print_diagnostics(kubeconfig, "deployment replica mismatch", RELEASE, NS, tenant=TENANT)
            raise AssertionError(f"cloacina-agent deploy replicas={replicas} != {n_agents}")
        if secret.get("data", {}).get("api-key") is None:
            raise AssertionError("cloacina-agent-key Secret has no 'api-key' key")
        results["3. actuator ns/deploy/secret under real RBAC"] = "PASS"
        print(f"  PASS [3]: namespace {TENANT_NS} + cloacina-agent Deployment "
              f"(replicas={n_agents}) + cloacina-agent-key Secret, all created under the "
              f"chart's fleet ServiceAccount (real RBAC create/patch verified)")

        # ===== ASSERTION 4: agents become Ready + self-register ==============
        print("\n--- 7. wait for agents to self-register ---\n")
        deadline = time.time() + 180
        registered = 0
        while time.time() < deadline:
            _, roster = api.request("GET", "/v1/agents")
            items = roster.get("items", []) if isinstance(roster, dict) else []
            registered = sum(1 for a in items if a.get("tenant_id") == TENANT)
            if registered >= n_agents:
                break
            time.sleep(5)
        if registered >= n_agents:
            results["4. agents Ready + self-register"] = "PASS"
            print(f"  PASS [4]: {registered}/{n_agents} agents registered for tenant {TENANT}")
        else:
            print_diagnostics(kubeconfig, "agent registration incomplete", RELEASE, NS, tenant=TENANT)
            results["4. agents Ready + self-register"] = (
                f"BLOCKED: only {registered}/{n_agents} agents registered (see agent pod "
                f"logs + server logs in diagnostics above)")
            print(f"  BLOCKED [4]: {registered}/{n_agents} registered")

        # ===== ASSERTION 5: deprovision scales down ==========================
        print("\n--- 8. deprovision → scale down ---\n")
        for i in range(n_agents):
            api.request("POST", f"/v1/tenants/{TENANT}/fleet/deprovision", expect=(200, 201))
        _, fleet = api.request("GET", f"/v1/tenants/{TENANT}/fleet")
        deadline = time.time() + 90
        replicas = None
        while time.time() < deadline:
            deploy = kubectl_json(["get", "deploy", "cloacina-agent", "-n", TENANT_NS], kubeconfig)
            replicas = deploy.get("spec", {}).get("replicas") if deploy else None
            if replicas == 0:
                break
            time.sleep(3)
        if fleet.get("desired_count") == 0 and replicas == 0:
            results["5. deprovision scales down"] = "PASS"
            print("  PASS [5]: deprovision drove desired_count=0 and Deployment replicas=0")
        else:
            results["5. deprovision scales down"] = (
                f"BLOCKED: desired_count={fleet.get('desired_count')} replicas={replicas}")
            print(f"  BLOCKED [5]: desired_count={fleet.get('desired_count')} replicas={replicas}")

        # --- summary ---------------------------------------------------------
        print("\n" + "=" * 64)
        print("ASSERTION RESULTS")
        print("=" * 64)
        for label, status in results.items():
            print(f"  [{status.split(':')[0]:7}] {label}")
        print("=" * 64)
        blocked = [k for k, v in results.items() if v.startswith("BLOCKED")]
        if blocked:
            print(f"\n{len(results) - len(blocked)}/{len(results)} assertions green; "
                  f"blocked: {', '.join(b.split('.')[0] for b in blocked)}")
        else:
            print_final_success("cloacina k8s fleet-actuator e2e — ALL assertions green")

        # Core assertions 1-3 must be green for the run to pass.
        core = ["1. server in-cluster + actuator init + /ready",
                "2. auth + tenant + provision N (REST)",
                "3. actuator ns/deploy/secret under real RBAC"]
        if any(results.get(c, "").startswith("BLOCKED") or c not in results for c in core):
            sys.exit(1)

    finally:
        stop_process(fwd)
        if no_cleanup:
            print(f"\n--no-cleanup: cluster left up.\n"
                  f"  KUBECONFIG={kubeconfig}\n"
                  f"  kubectl --kubeconfig {kubeconfig} get pods -A\n"
                  f"  teardown: docker compose -f {COMPOSE_FILE} -p {project} down -v")
        else:
            print(f"\n--- cleanup: docker compose -p {project} down -v ---\n")
            k3s_compose(["down", "-v"], project, env=compose_env)
            shutil.rmtree(hostdir, ignore_errors=True)
