"""An isolated k3s cluster with its own registry, and a server that the chart
installs in it.

The cluster and the registry are the compose project of
`.angreal/files/docker-compose.k8s.yaml`. The host pushes the images to
`REGISTRY_HOST`, and the cluster pulls them from `REGISTRY_K8S`. A lane gives
its own compose project, release, namespace and forward port, so that two lanes
do not meet. Each lane goes through the same chart and the same RBAC.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from pathlib import Path

from .paths import ANGREAL_DIR, REPO_ROOT
from .processes import run

COMPOSE_FILE = ANGREAL_DIR / "files" / "docker-compose.k8s.yaml"
CHART_DIR = REPO_ROOT / "charts" / "cloacina-server"
BOOTSTRAP_SECRET = "cloacina-bootstrap"

# Registry: host-published port vs the in-network name k3s pulls from.
# `CLOACINA_K8S_REGISTRY_PORT` and `CLOACINA_K8S_API_PORT` move the host ports
# of the registry and of the k3s API, so a second cluster can run beside the
# first (the compose file reads them too).
REGISTRY_HOST = f"localhost:{os.environ.get('CLOACINA_K8S_REGISTRY_PORT', '5050')}"
REGISTRY_K8S = "registry:5000"

# Source images to reuse with --skip-build (the running demo stack builds these
# from docker/Dockerfile.demo + docker/Dockerfile.agent on the current branch).
SRC_SERVER_IMAGE = "docker-server:latest"
SRC_AGENT_IMAGE = "docker-agent:latest"

# No Homebrew is assumed: the helm binary comes from get.helm.sh.
HELM_HINT = "download the helm binary from https://get.helm.sh and put it on $PATH"

# The label of the pods a harness runs itself (curl probes, upload pods,
# compilers): the values below list it in the chart's NetworkPolicies.
E2E_CLIENT_LABEL = "cloacina-e2e-client"


def k3s_compose(args: list, project: str, env: dict | None = None) -> subprocess.CompletedProcess:
    """Run `docker compose` on the k3s compose file for one project."""
    return run(["docker", "compose", "-f", str(COMPOSE_FILE), "-p", project, *args], env=env)


def kube_env(kubeconfig: Path) -> dict:
    """The environment with `KUBECONFIG` of the cluster."""
    return {**os.environ, "KUBECONFIG": str(kubeconfig)}


def kubectl(args: list, kubeconfig: Path, check: bool = True, capture: bool = False) -> subprocess.CompletedProcess:
    """Run `kubectl` on the cluster."""
    return run(["kubectl", *args], env=kube_env(kubeconfig), check=check, capture=capture)


def kubectl_json(args: list, kubeconfig: Path) -> dict | None:
    """The JSON of `kubectl <args> -o json`, or None when it fails."""
    proc = kubectl([*args, "-o", "json"], kubeconfig, check=False, capture=True)
    if proc.returncode != 0:
        return None
    try:
        return json.loads(proc.stdout)
    except json.JSONDecodeError:
        return None


def image_exists(ref: str) -> bool:
    """True when the local Docker has the image."""
    return run(["docker", "image", "inspect", ref], check=False, capture=True).returncode == 0


def prepare_images(tag: str, skip_build: bool, fresh_agent: bool = False) -> tuple[str, str]:
    """Build (or reuse) the server + agent images and push to the registry.

    With `fresh_agent` (and no `skip_build`) the agent is always built from
    this checkout too: the standing bring-up of the behaviour suite tags its
    images with the commit (CLOACINA-T-1293).

    Returns (server_ref_k8s, agent_ref_k8s) — references as the CLUSTER pulls
    them (registry:5000/...). Host pushes go to localhost:5050.

    The server is the component under test, so the server image is ALWAYS
    built fresh from the repo's root `Dockerfile` (cloacina-server bin only —
    the fastest correct recipe). The demo-stack `docker-server` image is built
    from `docker/Dockerfile.demo` and can lag the actuator code, so it is NOT
    reused unless you explicitly pass --skip-build (use only when the demo stack
    was just rebuilt on this branch).

    The agent binary (cloacina-agent, CLOACINA-T-0637) is older + stable, so a locally
    present `docker-agent:latest` (same `Dockerfile.agent` output) is reused to
    save a second heavy build; otherwise it is built fresh.
    """
    server_host = f"{REGISTRY_HOST}/cloacina-server:{tag}"
    agent_host = f"{REGISTRY_HOST}/cloacina-agent:{tag}"

    if skip_build:
        # Prefer images THIS harness already built+tagged locally as
        # localhost:5050/cloacina-{server,agent}:<tag> (a prior run on this same
        # --tag) — those carry the fresh actuator code. Only fall back to the
        # demo-stack images if the harness-tagged ones aren't present (and warn,
        # since the demo `docker-server` can lag the actuator code).
        if image_exists(server_host) and image_exists(agent_host):
            print(f"--skip-build: reusing already-built {server_host} + {agent_host}")
        else:
            print("--skip-build: harness-tagged images absent; falling back to demo-stack "
                  "images (WARNING: docker-server can lag the actuator code)")
            for src in (SRC_SERVER_IMAGE, SRC_AGENT_IMAGE):
                if not image_exists(src):
                    print(f"error: --skip-build but neither {server_host} nor {src} "
                          f"present; drop --skip-build to build fresh", file=sys.stderr)
                    sys.exit(2)
            if not image_exists(server_host):
                run(["docker", "tag", SRC_SERVER_IMAGE, server_host])
            if not image_exists(agent_host):
                run(["docker", "tag", SRC_AGENT_IMAGE, agent_host])
    else:
        print("building cloacina-server fresh (root Dockerfile, cloacina-server bin) "
              "— heavy Rust build, be patient")
        run(["docker", "build", "-t", server_host,
              "-f", str(REPO_ROOT / "Dockerfile"), str(REPO_ROOT)])
        if not fresh_agent and image_exists(SRC_AGENT_IMAGE):
            print(f"reusing existing {SRC_AGENT_IMAGE} for the agent (stable binary)")
            run(["docker", "tag", SRC_AGENT_IMAGE, agent_host])
        else:
            print("building cloacina-agent fresh (Dockerfile.agent)")
            run(["docker", "build", "-t", agent_host,
                  "-f", str(REPO_ROOT / "docker" / "Dockerfile.agent"), str(REPO_ROOT)])

    run(["docker", "push", server_host])
    run(["docker", "push", agent_host])

    return f"{REGISTRY_K8S}/cloacina-server:{tag}", f"{REGISTRY_K8S}/cloacina-agent:{tag}"


def server_logs(kubeconfig: Path, release: str, ns: str, tail: int = 300, prefix: bool = False) -> str:
    """The end of the logs of the server Deployment. `prefix` reads each
    container and puts the name of the pod before each line."""
    every_pod = ["--prefix=true", "--all-containers=true"] if prefix else []
    proc = kubectl(
        ["logs", f"deploy/{release}-cloacina-server", "-n", ns, f"--tail={tail}", *every_pod],
        kubeconfig, check=False, capture=True,
    )
    return (proc.stdout or "") + (proc.stderr or "")


def print_diagnostics(
    kubeconfig: Path, label: str, release: str, ns: str, tenant: str | None = None, prefix: bool = False
) -> None:
    """Print the pods, the server's logs and, with `tenant`, what the actuator
    made for that tenant."""
    print(f"\n===== DIAGNOSTICS: {label} =====", flush=True)
    kubectl(["get", "pods", "-A", "-o", "wide"], kubeconfig, check=False)
    print("----- server logs (tail 200) -----", flush=True)
    print(server_logs(kubeconfig, release, ns, tail=200, prefix=prefix), flush=True)
    if tenant is not None:
        tenant_ns = f"cloacina-tenant-{tenant}"
        agents = ["-l", "app.kubernetes.io/name=cloacina-agent", "-n", tenant_ns]
        kubectl(["get", "deploy,secret,ns", "-n", tenant_ns], kubeconfig, check=False)
        print("----- tenant agent pod describe -----", flush=True)
        kubectl(["describe", "pods", *agents], kubeconfig, check=False)
        print("----- tenant agent pod logs -----", flush=True)
        kubectl(["logs", *agents, "--tail=100", "--all-containers=true"], kubeconfig, check=False)
    print(f"===== END DIAGNOSTICS: {label} =====\n", flush=True)


def server_values(tag: str, agent_ref: str, bootstrap_secret: str = BOOTSTRAP_SECRET) -> str:
    """The helm values of a server under test: a Postgres in the cluster with
    no persistence, the Kubernetes actuator with the chart's own service
    account, and no autoscaler. So `desired_count` is what the lane sets, and
    a new tenant gets no agent by itself."""
    return (
        "image:\n"
        f"  repository: {REGISTRY_K8S}/cloacina-server\n"
        f"  tag: {tag}\n"
        "  pullPolicy: IfNotPresent\n"
        "postgresql:\n"
        "  enabled: true\n"
        "  persistence:\n"
        "    enabled: false\n"
        "  auth:\n"
        "    username: cloacina\n"
        "    password: cloacina\n"
        "    database: cloacina\n"
        # CLOACINA-T-1069: k3s enforces NetworkPolicy. The compilers the
        # harnesses apply carry E2E_CLIENT_LABEL.
        "  networkPolicy:\n"
        "    from:\n"
        f"      - podSelector: {{matchLabels: {{{E2E_CLIENT_LABEL}: \"true\"}}}}\n"
        "apiKeySecretRef:\n"
        f"  name: {bootstrap_secret}\n"
        "  key: bootstrap-key\n"
        "fleet:\n"
        "  actuator: kubernetes\n"
        f"  agentImage: {agent_ref}\n"
        # agentServerUrl is intentionally left to the chart DEFAULT, which now
        # renders the cross-namespace Service FQDN
        # (http://<fullname>.<namespace>.svc.cluster.local:<port>). Agents run
        # in per-tenant namespaces (cloacina-tenant-<t>) from which the short
        # service name does NOT resolve — so leaving this unset exercises that
        # the chart default is correct (regression guard for the CLOACINA-T-0815 FQDN fix).
        "server:\n"
        # CLOACINA-T-1069: the API port admits the curl and upload pods the
        # harnesses run (E2E_CLIENT_LABEL) and the agents a driver applies
        # itself with fleet.actuator=none (the actuator's own rule covers them
        # only with fleet.actuator=kubernetes).
        "  networkPolicy:\n"
        "    from:\n"
        f"      - podSelector: {{matchLabels: {{{E2E_CLIENT_LABEL}: \"true\"}}}}\n"
        '      - namespaceSelector: {matchLabels: {cloacina.managed: "true"}}\n'
        '        podSelector: {matchLabels: {cloacina.managed: "true"}}\n'
        "  extraEnv:\n"
        # Keep reconcile running but stop the util-based autoscaler from
        # scaling our hand-provisioned agents back to floor=0 (util is 0
        # — no workflows run in this harness).
        '    - {name: CLOACINA_AUTOSCALE, value: "false"}\n'
        '    - {name: CLOACINA_AUTOSCALE_INTERVAL_S, value: "5"}\n'
        # Deterministic: tenant creation must NOT auto-provision; we drive
        # desired_count explicitly through the provision API.
        '    - {name: CLOACINA_INITIAL_AGENTS, value: "0"}\n'
        '    - {name: RUST_LOG, value: "info,cloacina_server=debug"}\n'
    )


def bring_up_cluster(
    project: str, hostdir: Path, compose_env: dict, kubeconfig: Path, reuse: bool = False
) -> None:
    """compose-up k3s + registry, translate the kubeconfig, confirm nodes ready.

    With `reuse=True`, a usable existing kubeconfig (nodes reachable) short-
    circuits the whole bring-up so a soak can attach to an already-running
    platform (`--reuse-cluster`).
    """
    if reuse and kubeconfig.exists():
        probe = run(["kubectl", "get", "nodes"], env=kube_env(kubeconfig),
                     check=False, capture=True)
        if probe.returncode == 0:
            print("  reuse: existing k3s cluster reachable — skipping substrate bring-up")
            return
        print("  reuse requested but cluster not reachable; bringing it up")
    # --wait only on the long-running healthchecked services; the init/copy
    # containers run to completion and `--wait` treats any exit (even 0) as a
    # failure — start those separately and poll for the kubeconfig file.
    k3s_compose(["up", "-d", "--wait", "registry", "k3s"], project, env=compose_env)
    k3s_compose(["up", "-d", "init-kubeconfig", "copy-kubeconfig"], project, env=compose_env)
    deadline = time.time() + 60
    while not kubeconfig.exists() and time.time() < deadline:
        time.sleep(1)
    if not kubeconfig.exists():
        raise AssertionError(f"kubeconfig never materialised at {kubeconfig}")
    kubectl(["get", "nodes"], kubeconfig)


def helm_deploy_server(
    kubeconfig: Path,
    hostdir: Path,
    values: str,
    *,
    release: str,
    ns: str,
    bootstrap_key: str,
    bootstrap_secret: str = BOOTSTRAP_SECRET,
    reuse: bool = False,
    upgrade_existing: bool = False,
) -> None:
    """Make the namespace and the bootstrap Secret, and install the server
    from the chart of this checkout.

    `values` is the text of the values file, for example `server_values(...)`.
    `reuse` leaves a release that is there as it is. With `upgrade_existing`
    too, such a release is upgraded with these values: a new image rolls the
    server, and the same values change nothing (CLOACINA-T-1293).
    """
    deployment = f"deploy/{release}-cloacina-server"
    rollout = ["rollout", "status", deployment, "-n", ns, "--timeout=5m"]
    installed = reuse and run(
        ["helm", "status", release, "-n", ns], env=kube_env(kubeconfig), check=False, capture=True
    ).returncode == 0
    if installed and not upgrade_existing:
        print(f"  reuse: helm release '{release}' already deployed — skipping install")
        kubectl(rollout, kubeconfig)
        return
    if installed:
        print(f"  reuse: helm release '{release}' already deployed — upgrading it")
    else:
        # With `reuse`, a namespace of an earlier run may be there.
        kubectl(["create", "namespace", ns], kubeconfig, check=not reuse)
        kubectl(["create", "secret", "generic", bootstrap_secret, "-n", ns,
                 f"--from-literal=bootstrap-key={bootstrap_key}"], kubeconfig, check=not reuse)

    values_file = hostdir / "values.yaml"
    values_file.write_text(values)
    verb = ["upgrade", "--install"] if reuse else ["install"]
    try:
        run(["helm", *verb, release, str(CHART_DIR), "-n", ns,
             "-f", str(values_file), "--wait", "--timeout=8m"], env=kube_env(kubeconfig))
    except subprocess.CalledProcessError:
        print_diagnostics(kubeconfig, "helm install failed", release, ns)
        raise
    kubectl(rollout, kubeconfig)


def start_port_forward(
    kubeconfig: Path, ns: str, service: str, port: int, service_port: int = 8080
) -> tuple[subprocess.Popen, str]:
    """Start a `kubectl port-forward` to a Service. Returns the process and
    the base URL. The caller waits for the URL and stops the process."""
    proc = subprocess.Popen(
        ["kubectl", "port-forward", f"svc/{service}", f"{port}:{service_port}", "-n", ns],
        env=kube_env(kubeconfig),
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    return proc, f"http://127.0.0.1:{port}"
