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
    `CLOACINA_K8S_REGISTRY_PORT` (default 15050). Port 6443 is refused: the
    standing cluster has it;
  - its own kubeconfig, in a temporary folder. No command here reads the
    default kubeconfig.

Steps: build the server and compiler images from this checkout, a test CA
and a copy of the compiler image that trusts it; start k3s and the
registry; push the images; helm install the server with the lane's values
(build caps, the secrets key, tenant builds as Jobs); run the checks; tear
the cluster, its volumes and the images down.

The copy of the compiler image here also sets
`CLOACINA_COMPILER_BUILD_RLIMIT_PROCS=4096`. `RLIMIT_NPROC` counts the
threads of a uid in the whole kernel. The Docker Desktop VM is shared, and
its other stacks run hundreds of threads as uid 10001, over the default of
256: a build child could not start a thread.

The checks default to `limits,sources` (build limits and package sources).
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

from .._utils import print_final_success, print_section_header
from .k8s_fleet import CHART_DIR, COMPOSE_FILE, HELM_HINT, _check_tool, _compose, _run, bring_up_cluster

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

PROJECT_ROOT = Path(angreal.get_root()).parent
SCRIPT = PROJECT_ROOT / "scripts" / "build_jobs_e2e.py"
CA_DOCKERFILE = PROJECT_ROOT / ".github" / "kind" / "compiler-test-ca.Dockerfile"
STANDING_API_PORT = "6443"
REGISTRY_K8S = "registry:5000"
NS = "cloacina-e2e"
RELEASE = "cloacina"
FWD_PORT = "18197"
MIN_FREE_GIB = 30
NPROC = 4096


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
    tag: {tag}-ca
fleet:
  actuator: kubernetes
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
    about="Build Jobs e2e (build limits, package sources) on an isolated local k3s (CLOACINA-T-1487)",
    when_to_use=[
        "checking build limits and tenant package sources on a real cluster before a PR",
        "running the checks of the 'Build Jobs e2e (kind)' CI lane without kind",
    ],
    when_not_to_use=["unit testing", "running without docker", "the standing cluster"],
)
@angreal.argument(name="no_cleanup", long="no-cleanup", takes_value=False, is_flag=True,
                  help="Keep the k3s cluster, its volumes and the images")
@angreal.argument(name="skip_build", long="skip-build", takes_value=False, is_flag=True,
                  help="Reuse the server and compiler images of a --no-cleanup run")
@angreal.argument(name="tag", long="tag", default_value="build-jobs-e2e",
                  help="Image tag in the local registry (default build-jobs-e2e)")
@angreal.argument(name="checks", long="checks", default_value="limits,sources",
                  help="Checks of scripts/build_jobs_e2e.py (default limits,sources)")
def build_jobs(no_cleanup=False, skip_build=False, tag="build-jobs-e2e", checks="limits,sources"):
    for tool, hint in (("docker", "install Docker Desktop"), ("kubectl", "sudo port install kubectl"),
                       ("helm", HELM_HINT), ("openssl", "sudo port install openssl"),
                       ("cargo", "install rustup")):
        _check_tool(tool, hint)
    api_port = os.environ.get("CLOACINA_K8S_API_PORT", "16443")
    registry_port = os.environ.get("CLOACINA_K8S_REGISTRY_PORT", "15050")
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
    ca_image = f"{registry}/cloacina-compiler:{tag}-ca"
    ca_dir = hostdir / "ca"

    print_section_header(f"Build Jobs e2e on k3s (project {project}, API :{api_port}, "
                         f"registry :{registry_port}, {free:.0f} GiB free)")
    code = 1
    try:
        print("\n--- 1. cloacinactl, the test CA and the images ---\n")
        _run(["cargo", "build", "-p", "cloacinactl"], env=os.environ.copy())
        target = Path(os.environ.get("CARGO_TARGET_DIR", PROJECT_ROOT / "target"))
        cloacinactl = target / "debug" / "cloacinactl"
        _run([sys.executable, str(SCRIPT), "--make-test-ca", str(ca_dir)])
        if not skip_build:
            _run(["docker", "build", "-t", server_image, "-f", str(PROJECT_ROOT / "Dockerfile"),
                  str(PROJECT_ROOT)])
            _run(["docker", "build", "-t", compiler_image,
                  "-f", str(PROJECT_ROOT / "deploy" / "docker" / "compiler.Dockerfile"),
                  str(PROJECT_ROOT)])
        _run(["docker", "build", "-t", ca_image, "--build-arg", f"BASE={compiler_image}",
              "-f", str(CA_DOCKERFILE), str(ca_dir)])
        # RLIMIT_NPROC counts every thread of a uid in the kernel, not in the
        # pod. On Docker Desktop the VM is shared: the other stacks run
        # hundreds of threads as uid 10001, over the compiler's default of
        # 256, and the describe step cannot start a thread. Here only, the
        # build children get 4096.
        print(f"$ docker build -t {ca_image} (ENV CLOACINA_COMPILER_BUILD_RLIMIT_PROCS={NPROC})")
        subprocess.run(["docker", "build", "-t", ca_image, "-f", "-", str(ca_dir)],
                       input=f"FROM {ca_image}\nENV CLOACINA_COMPILER_BUILD_RLIMIT_PROCS={NPROC}\n",
                       text=True, check=True)

        print("\n--- 2. k3s and the registry ---\n")
        bring_up_cluster(project, hostdir, compose_env, kubeconfig)
        for image in (server_image, ca_image):
            _run(["docker", "push", image])

        print("\n--- 3. helm install ---\n")
        key_file = hostdir / "bootstrap-key"
        kek_file = hostdir / "secret-kek"
        _write_private(key_file, secrets.token_hex(24))
        _write_private(kek_file, secrets.token_hex(32))
        _run(["kubectl", "create", "namespace", NS], env=env)
        _run(["kubectl", "create", "secret", "generic", "cloacina-bootstrap", "-n", NS,
              f"--from-file=bootstrap-key={key_file}"], env=env)
        _run(["kubectl", "create", "secret", "generic", "cloacina-secret-kek", "-n", NS,
              f"--from-file=kek={kek_file}"], env=env)
        values = hostdir / "values.yaml"
        _write_private(values, _values(tag, secrets.token_hex(16)))
        _run(["helm", "install", RELEASE, str(CHART_DIR), "-n", NS, "-f", str(values),
              "--wait", "--timeout=8m"], env=env)
        _run(["kubectl", "rollout", "status", f"deployment/{RELEASE}-cloacina-server", "-n", NS,
              "--timeout=5m"], env=env)

        print(f"\n--- 4. scripts/build_jobs_e2e.py --checks {checks} ---\n")
        code = subprocess.run(
            [sys.executable, "-u", str(SCRIPT), "--key-file", str(key_file),
             "--cloacinactl", str(cloacinactl), "--test-ca-dir", str(ca_dir),
             "--checks", checks, "--port", FWD_PORT],
            env=env, cwd=str(PROJECT_ROOT), check=False).returncode
        if code == 0:
            print_final_success(f"Build Jobs e2e on k3s: {checks} passed")
    finally:
        if no_cleanup:
            print(f"\n--no-cleanup: cluster and images kept.\n"
                  f"  KUBECONFIG={kubeconfig}\n"
                  f"  teardown: docker compose -f {COMPOSE_FILE} -p {project} down -v; "
                  f"docker rmi {server_image} {compiler_image} {ca_image}")
        else:
            print(f"\n--- cleanup: docker compose -p {project} down -v, the images ---\n")
            _compose(["down", "-v"], project, env=compose_env)
            _run(["docker", "rmi", "-f", server_image, compiler_image, ca_image], check=False)
            shutil.rmtree(hostdir, ignore_errors=True)
        sys.stdout.flush()
    sys.exit(code)
