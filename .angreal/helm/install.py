"""helm test — install the server chart on a kind cluster, and ask for `/health`.

It builds the image of the server, loads it into the cluster, installs the
chart with its bundled Postgres, and deletes the cluster at the end.

It needs:
  - docker (running)
  - kind (`port install kind` or `brew install kind`)
  - helm (`port install kubernetes-helm` or `brew install helm`)
  - kubectl
"""

import os
import subprocess
import sys
import time
import uuid
from pathlib import Path

import angreal  # type: ignore
from harness.k3s import CHART_DIR
from harness.paths import REPO_ROOT
from harness.processes import require_tool, run

from .kind import kind_cluster_name, wait_rollout
from .render import FLEET_CHOICE

IMAGE_TAG = "cloacina-server:helm-e2e"
RELEASE_NAME = "cloacina-e2e"
NAMESPACE = "cloacina-e2e"

helm = angreal.command_group(name="helm", about="commands for Helm chart testing")


def _kubectl_get_health(namespace: str, service: str) -> bool:
    """Run a curl pod against the service and check /health → 200."""
    cmd = [
        "kubectl", "run", f"healthcheck-{uuid.uuid4().hex[:4]}",
        "-n", namespace,
        # CLOACINA-T-1069: the release lists this label in
        # server.networkPolicy.from.
        "--labels=cloacina-e2e-client=true",
        "--rm", "--restart=Never", "-i",
        "--image=curlimages/curl:8.10.1",
        "--",
        "curl", "-fsSL", "-o", "/dev/null", "-w", "%{http_code}",
        f"http://{service}:8080/health",
    ]
    print(f"$ {' '.join(cmd)}", flush=True)
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    print(proc.stdout)
    print(proc.stderr, file=sys.stderr)
    if proc.returncode != 0:
        return False
    # The HTTP code is on the last line of stdout; curlimages sometimes
    # interleaves with pod-cleanup chatter, so search for "200".
    return "200" in proc.stdout


@helm()
@angreal.command(
    name="test",
    about="end-to-end helm chart install on a kind cluster + /health curl",
)
def helm_test():
    require_tool("docker", "install Docker Desktop or colima")
    require_tool("kind", "sudo port install kind  # or brew install kind")
    require_tool("kubectl", "sudo port install kubectl")
    require_tool("helm", "sudo port install kubernetes-helm")

    cluster = kind_cluster_name()
    kubeconfig = Path(os.environ.get("KUBECONFIG", str(Path.home() / ".kube" / "config")))
    print(f"\n=== cloacina-server helm e2e ({cluster}) ===\n")

    try:
        # Step 1: build the image.
        print("\n--- 1. Build cloacina-server image (this may take a while) ---\n")
        run([
            "docker", "build",
            "-t", IMAGE_TAG,
            "-f", str(REPO_ROOT / "Dockerfile"),
            str(REPO_ROOT),
        ])

        # Step 2: kind cluster.
        print("\n--- 2. Create kind cluster ---\n")
        run(["kind", "create", "cluster", "--name", cluster, "--wait", "120s"])

        # Step 3: load image.
        print("\n--- 3. Load image into kind ---\n")
        run(["kind", "load", "docker-image", IMAGE_TAG, "--name", cluster])

        # Step 4: helm dependency update (vendor Bitnami postgres).
        print("\n--- 4. helm dependency update ---\n")
        run(["helm", "dependency", "update", str(CHART_DIR)])

        # Step 5: install the chart.
        print("\n--- 5. helm install (bundled postgres) ---\n")
        password = uuid.uuid4().hex
        run([
            "helm", "install", RELEASE_NAME, str(CHART_DIR),
            "--namespace", NAMESPACE, "--create-namespace",
            "--set", f"image.repository={IMAGE_TAG.split(':')[0]}",
            "--set", f"image.tag={IMAGE_TAG.split(':')[1]}",
            "--set", "image.pullPolicy=Never",  # use loaded image, never pull
            # CLOACINA-T-1069: the /health check pod reaches the API port.
            "--set-string",
            "server.networkPolicy.from[0].podSelector.matchLabels.cloacina-e2e-client=true",
            "--set", "postgresql.enabled=true",
            "--set", f"postgresql.auth.password={password}",
            # CLOACINA-T-1075: the install must say where tasks run; this
            # test checks /health only and runs no agent.
            "--set", FLEET_CHOICE,
            "--wait", "--timeout=8m",
        ])

        # Step 6: rollout + health probe.
        print("\n--- 6. Verify pod ready + /health ---\n")
        wait_rollout(f"{RELEASE_NAME}-cloacina-server", NAMESPACE, timeout="5m")
        # Settle a beat so probes pass at least once.
        time.sleep(3)
        ok = _kubectl_get_health(NAMESPACE, f"{RELEASE_NAME}-cloacina-server")
        if not ok:
            # Dump diagnostics before failing.
            run(["kubectl", "get", "pods", "-n", NAMESPACE], check=False)
            run([
                "kubectl", "logs",
                "-l", f"app.kubernetes.io/instance={RELEASE_NAME}",
                "-n", NAMESPACE, "--tail=200",
            ], check=False)
            print("\n✗ /health did not return 200", file=sys.stderr)
            sys.exit(1)

        print("\n✓ chart installed, pod ready, /health = 200")

    finally:
        # Always tear the cluster down — leftovers eat host resources fast.
        print(f"\n--- cleanup: kind delete cluster {cluster} ---\n")
        run(["kind", "delete", "cluster", "--name", cluster], check=False)
        _ = kubeconfig  # keep linter quiet
