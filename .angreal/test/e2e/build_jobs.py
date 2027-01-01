# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.

"""The Build Jobs e2e checks on a local, isolated k3s (CLOACINA-T-1487).

CI runs scripts/build_jobs_e2e.py on kind ("Build Jobs e2e (kind)" in
.github/workflows/ci.yml). This command runs the same script on a k3s of its
own, from the compose harness of the k8s e2e tests
(.angreal/files/docker-compose.k8s.yaml), with:

  - its own compose project, `cloacina-build-jobs-e2e-<random>`;
  - its own host ports: `CLOACINA_K8S_API_PORT` (default 16443) and
    `CLOACINA_K8S_REGISTRY_PORT` (default 15050), and the port of the server's
    port-forward, `CLOACINA_K8S_FORWARD_PORT` (default 18197). Port 6443 is
    refused: the standing cluster has it;
  - its own kubeconfig, in a temporary folder. No command here reads the
    default kubeconfig.

Steps: build the server, compiler and agent images from this checkout; start k3s
and the registry; push the images; helm install the server with the lane's
values (build caps, the secrets key, tenant builds as Jobs); run the checks;
tear the cluster, its volumes and the images down. The sources check gives
its test CA to the server as `extraCaBundle` (CLOACINA-T-1497).

The checks default to `limits,sources` (build limits and package sources)
and `tenantsfile,poolsecrets,workflowsecrets,members` (the tenants file,
pool Secrets, workflow secrets, and members through a Dex in the cluster,
CLOACINA-T-1520).
`tenant-cap` needs two workers, and `upgrade` the image names of kind: they
run on kind only.

Run:  angreal test e2e build-jobs
      angreal test e2e build-jobs --skip-build     # images of a --no-cleanup run
      angreal test e2e build-jobs --no-cleanup     # keep the cluster and images
"""

import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

import angreal  # type: ignore
from harness.k3s import (
    CHART_DIR,
    COMPOSE_FILE,
    HELM_HINT,
    REGISTRY_K8S,
    bring_up_cluster,
    k3s_compose,
)
from harness.output import print_final_success, print_section_header
from harness.paths import REPO_ROOT
from harness.processes import require_tool, run

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

SCRIPT = REPO_ROOT / "scripts" / "build_jobs_e2e.py"
STANDING_API_PORT = "6443"
NS = "cloacina-e2e"
RELEASE = "cloacina"
MIN_FREE_GIB = 30
DEFAULT_CHECKS = "limits,sources,tenantsfile,poolsecrets,workflowsecrets,members"


def _values(tag: str, db_password: str) -> str:
    """The helm values of the CI lane, with the images of the local registry."""
    return f"""\
image:
  repository: {REGISTRY_K8S}/cloacina-server
  tag: {tag}
  pullPolicy: IfNotPresent
postgresql:
  enabled: true
  auth:
    password: {db_password}
apiKeySecretRef:
  name: cloacina-bootstrap
  key: bootstrap-key
compiler:
  image:
    repository: {REGISTRY_K8S}/cloacina-compiler
    tag: {tag}
fleet:
  actuator: kubernetes
  agentImage: {REGISTRY_K8S}/cloacina-agent:{tag}
  compiler:
    enabled: true
    maxBuilds: 16
    resources:
      requests:
        cpu: 100m
        memory: 256Mi
      limits:
        cpu: "2"
        memory: 3Gi
    buildCaps:
      cpuRequest: "1"
      memoryRequest: 1Gi
      cpuLimit: "3"
      memoryLimit: 4Gi
      timeoutSeconds: 1200
    cache:
      kind: volume
      accessMode: ReadWriteOnce
server:
  extraEnv:
    - {{name: CLOACINA_AUTOSCALE, value: "false"}}
    - {{name: CLOACINA_AUTOSCALE_INTERVAL_S, value: "3"}}
    - {{name: CLOACINA_INITIAL_AGENTS, value: "0"}}
    - name: CLOACINA_SECRET_KEK
      valueFrom: {{secretKeyRef: {{name: cloacina-secret-kek, key: kek}}}}
"""


def _free_gib() -> float:
    path = "/System/Volumes/Data" if os.path.isdir("/System/Volumes/Data") else "/"
    return shutil.disk_usage(path).free / (1 << 30)


def _write_private(path: Path, value: str) -> None:
    path.write_text(value)
    path.chmod(0o600)


@test()
@e2e()
@angreal.command(
    name="build-jobs",
    about="Build Jobs e2e (build limits, package sources, tenants file, pool and workflow "
          "Secrets) on an isolated local k3s (CLOACINA-T-1487, CLOACINA-T-1520)",
    when_to_use=[
        "checking build limits and tenant package sources on a real cluster before a PR",
        "checking the tenants file, pool Secrets and workflow secrets on a real cluster",
        "running the checks of the 'Build Jobs e2e (kind)' CI lane without kind",
    ],
    when_not_to_use=["unit testing", "running without docker", "the standing cluster"],
    tool=angreal.ToolDescription(
        "Starts a k3s cluster in Docker with a compose project of its own. At the end it removes the "
        "containers and the volumes of that project, and nothing of a different project. "
        "With `--no-cleanup` they stay.",
        risk_level="destructive",
    ),
)
@angreal.argument(name="no_cleanup", long="no-cleanup", takes_value=False, is_flag=True,
                  help="Keep the k3s cluster, its volumes and the images")
@angreal.argument(name="skip_build", long="skip-build", takes_value=False, is_flag=True,
                  help="Reuse the server, compiler and agent images of a --no-cleanup run")
@angreal.argument(name="tag", long="tag", default_value="build-jobs-e2e",
                  help="Image tag in the local registry (default build-jobs-e2e)")
@angreal.argument(name="checks", long="checks", default_value=DEFAULT_CHECKS,
                  help=f"Checks of scripts/build_jobs_e2e.py (default {DEFAULT_CHECKS})")
def build_jobs(no_cleanup=False, skip_build=False, tag="build-jobs-e2e", checks=DEFAULT_CHECKS):
    for tool, hint in (("docker", "install Docker Desktop"), ("kubectl", "sudo port install kubectl"),
                       ("helm", HELM_HINT), ("openssl", "sudo port install openssl"),
                       ("cargo", "install rustup")):
        require_tool(tool, hint)
    api_port = os.environ.get("CLOACINA_K8S_API_PORT", "16443")
    registry_port = os.environ.get("CLOACINA_K8S_REGISTRY_PORT", "15050")
    forward_port = os.environ.get("CLOACINA_K8S_FORWARD_PORT", "18197")
    if api_port == STANDING_API_PORT:
        print(f"error: port {STANDING_API_PORT} belongs to the standing cluster; "
              "set CLOACINA_K8S_API_PORT to another port", file=sys.stderr)
        sys.exit(2)
    free = _free_gib()
    if free < MIN_FREE_GIB:
        print(f"error: {free:.0f} GiB free, under {MIN_FREE_GIB} GiB", file=sys.stderr)
        sys.exit(2)

    project = f"cloacina-build-jobs-e2e-{uuid.uuid4().hex[:8]}"
    hostdir = Path(tempfile.mkdtemp(prefix="cloacina-build-jobs-e2e-"))
    kubeconfig = hostdir / "kubeconfig.host.yaml"
    env = {**os.environ, "KUBECONFIG": str(kubeconfig)}
    compose_env = {**os.environ, "CLOACINA_K8S_E2E_HOSTDIR": str(hostdir),
                   "CLOACINA_K8S_API_PORT": api_port,
                   "CLOACINA_K8S_REGISTRY_PORT": registry_port}
    registry = f"localhost:{registry_port}"
    server_image = f"{registry}/cloacina-server:{tag}"
    compiler_image = f"{registry}/cloacina-compiler:{tag}"
    agent_image = f"{registry}/cloacina-agent:{tag}"

    print_section_header(f"Build Jobs e2e on k3s (project {project}, API :{api_port}, "
                         f"registry :{registry_port}, {free:.0f} GiB free)")
    code = 1
    try:
        print("\n--- 1. cloacinactl and the images ---\n")
        run(["cargo", "build", "--bin", "cloacinactl"], env=os.environ.copy())
        target = Path(os.environ.get("CARGO_TARGET_DIR", REPO_ROOT / "target"))
        cloacinactl = target / "debug" / "cloacinactl"
        if not skip_build:
            run(["docker", "build", "-t", server_image, "-f", str(REPO_ROOT / "Dockerfile"),
                  str(REPO_ROOT)])
            run(["docker", "build", "-t", compiler_image,
                  "-f", str(REPO_ROOT / "deploy" / "docker" / "compiler.Dockerfile"),
                  str(REPO_ROOT)])
            run(["docker", "build", "-t", agent_image,
                  "-f", str(REPO_ROOT / "docker" / "Dockerfile.agent"), str(REPO_ROOT)])
        print("\n--- 2. k3s and the registry ---\n")
        bring_up_cluster(project, hostdir, compose_env, kubeconfig)
        for image in (server_image, compiler_image, agent_image):
            run(["docker", "push", image])

        print("\n--- 3. helm install ---\n")
        key_file = hostdir / "bootstrap-key"
        kek_file = hostdir / "secret-kek"
        _write_private(key_file, secrets.token_hex(24))
        _write_private(kek_file, secrets.token_hex(32))
        run(["kubectl", "create", "namespace", NS], env=env)
        run(["kubectl", "create", "secret", "generic", "cloacina-bootstrap", "-n", NS,
              f"--from-file=bootstrap-key={key_file}"], env=env)
        run(["kubectl", "create", "secret", "generic", "cloacina-secret-kek", "-n", NS,
              f"--from-file=kek={kek_file}"], env=env)
        values = hostdir / "values.yaml"
        _write_private(values, _values(tag, secrets.token_hex(16)))
        run(["helm", "install", RELEASE, str(CHART_DIR), "-n", NS, "-f", str(values),
              "--wait", "--timeout=8m"], env=env)
        run(["kubectl", "rollout", "status", f"deployment/{RELEASE}-cloacina-server", "-n", NS,
              "--timeout=5m"], env=env)

        print(f"\n--- 4. scripts/build_jobs_e2e.py --checks {checks} ---\n")
        code = subprocess.run(
            [sys.executable, "-u", str(SCRIPT), "--key-file", str(key_file),
             "--cloacinactl", str(cloacinactl), "--checks", checks, "--port", forward_port],
            env=env, cwd=str(REPO_ROOT), check=False).returncode
        if code == 0:
            print_final_success(f"Build Jobs e2e on k3s: {checks} passed")
    finally:
        if no_cleanup:
            print(f"\n--no-cleanup: cluster and images kept.\n"
                  f"  KUBECONFIG={kubeconfig}\n"
                  f"  teardown: docker compose -f {COMPOSE_FILE} -p {project} down -v; "
                  f"docker rmi {server_image} {compiler_image} {agent_image}")
        else:
            print(f"\n--- cleanup: docker compose -p {project} down -v, the images ---\n")
            k3s_compose(["down", "-v"], project, env=compose_env)
            run(["docker", "rmi", "-f", server_image, compiler_image, agent_image], check=False)
            shutil.rmtree(hostdir, ignore_errors=True)
        sys.stdout.flush()
    sys.exit(code)
