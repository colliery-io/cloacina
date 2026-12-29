"""helm fleet — a server, a compiler and agents in containers on a kind cluster
(CLOACINA-T-0637)."""

import subprocess
import tempfile
import time
from pathlib import Path

import angreal  # type: ignore
from harness.binaries import build_binaries
from harness.cloacinactl import (
    ENDED,
    cloacinactl,
    execution_status,
    require_build,
    run_workflow,
    set_profile,
    upload_package,
)
from harness.fixtures import COMPILER_IMAGE_WORKSPACE, stage_fixture
from harness.k3s import CHART_DIR
from harness.paths import REPO_ROOT
from harness.processes import require_tool, run, stop_process
from harness.waits import wait_until

from .kind import kind_cluster_name, wait_rollout

helm = angreal.command_group(name="helm", about="commands for Helm chart testing")

FLEET_RELEASE = "fleet-e2e"
FLEET_NS = "cloacina-fleet-e2e"
FLEET_BOOTSTRAP_KEY = "fleet-e2e-bootstrap-key"
FLEET_AGENT_REPLICAS = 2
FLEET_FWD_PORT = 18090

SERVER_IMG = "cloacina-server:fleet-e2e"
AGENT_IMG = "cloacina-agent:fleet-e2e"
COMPILER_IMG = "cloacina-compiler:fleet-e2e"


def _compiler_manifest() -> str:
    db = f"postgres://cloacina:cloacina@{FLEET_RELEASE}-postgresql:5432/cloacina"
    return f"""
apiVersion: apps/v1
kind: Deployment
metadata:
  name: cloacina-compiler
  namespace: {FLEET_NS}
  labels:
    app: cloacina-compiler
spec:
  replicas: 1
  selector:
    matchLabels:
      app: cloacina-compiler
  template:
    metadata:
      labels:
        app: cloacina-compiler
    spec:
      containers:
        - name: compiler
          image: {COMPILER_IMG}
          imagePullPolicy: Never
          args:
            - "--bind"
            - "0.0.0.0:9000"
            - "--poll-interval-ms"
            - "500"
            - "--verbose"
            # Tell the compiler the shared target dir explicitly. The image
            # bakes ENV CARGO_TARGET_DIR=/workspace/target so the warm cache
            # (cloacina + ~100 deps from the image build) is reused — BUT the
            # compiler only knows where cargo *writes* the cdylib if it owns
            # the dir via this flag. Without it, config.cargo_target_dir is
            # None and post-build discovery looks in the package-local
            # `target/release` while cargo (inheriting the env) wrote to
            # /workspace/target/release → "expected lib...so in .../target/
            # release" (build.rs:411-418, 531-536). Flag == env keeps both
            # sides pointed at the same dir.
            - "--cargo-target-dir"
            - "/workspace/target"
            # The fixtures name the crates of the image's checkout by their
            # absolute path (CLOACINA-T-1728).
            - "--allow-local-path"
            - "{COMPILER_IMAGE_WORKSPACE}"
            # `--cargo-flags-replace=<v>` (equals form) — clap won't take a
            # hyphen-led value in the two-token form, so the `=` assigns
            # verbatim. This is the explicit FULL OVERRIDE of the default
            # `build --release --lib --frozen --offline` list (T-0918),
            # dropping the offline posture for the in-cluster online build
            # (kind pods have egress). Plain `--cargo-flag` appends instead.
            - "--cargo-flags-replace=build"
            - "--cargo-flags-replace=--release"
            - "--cargo-flags-replace=--lib"
          env:
            - name: DATABASE_URL
              value: "{db}"
          ports:
            - containerPort: 9000
          readinessProbe:
            httpGet:
              path: /health
              port: 9000
            initialDelaySeconds: 3
            periodSeconds: 3
"""


def _agent_manifest() -> str:
    server_url = f"http://{FLEET_RELEASE}-cloacina-server:8080"
    return f"""
apiVersion: apps/v1
kind: Deployment
metadata:
  name: cloacina-agent
  namespace: {FLEET_NS}
  labels:
    app: cloacina-agent
spec:
  replicas: {FLEET_AGENT_REPLICAS}
  selector:
    matchLabels:
      app: cloacina-agent
  template:
    metadata:
      labels:
        app: cloacina-agent
    spec:
      containers:
        - name: agent
          image: {AGENT_IMG}
          imagePullPolicy: Never
          args:
            - "--max-concurrency"
            - "2"
          env:
            - name: CLOACINA_SERVER
              value: "{server_url}"
            - name: CLOACINA_API_KEY
              valueFrom:
                secretKeyRef:
                  name: fleet-bootstrap
                  key: key
"""


def _kubectl_apply_stdin(manifest: str) -> None:
    print("$ kubectl apply -f - <<manifest", flush=True)
    subprocess.run(
        ["kubectl", "apply", "-f", "-"],
        input=manifest, text=True, check=True,
    )


def _upload_and_compile(home: Path, fixture: str) -> None:
    """Upload a fixture and wait until the compiler of the cluster has built it.
    A failed build prints the state and the logs of the compiler first."""
    staged = stage_fixture(home, fixture, workspace=COMPILER_IMAGE_WORKSPACE)
    try:
        require_build(home, upload_package(home, staged), timeout_s=900.0, interval_s=5.0, check=False)
    except AssertionError:
        _dump_diag("cloacina-compiler", "app=cloacina-compiler")
        raise


def _agent_pods() -> list:
    """Names of LIVE cloacina-agent pods — Running and not Terminating. A
    scaled-down pod stays in the list (phase=Running + deletionTimestamp) for
    its grace period, so filter those out to avoid counting a dying pod."""
    import json as _json
    out = subprocess.run(
        ["kubectl", "get", "pods", "-l", "app=cloacina-agent", "-n", FLEET_NS, "-o", "json"],
        capture_output=True, text=True, check=True,
    ).stdout
    try:
        items = _json.loads(out).get("items", [])
    except Exception:
        return []
    live = []
    for p in items:
        meta, st = p.get("metadata", {}), p.get("status", {})
        if meta.get("deletionTimestamp"):
            continue  # terminating
        if st.get("phase") == "Running":
            live.append(meta.get("name"))
    return live


def _wait_agent_pods(n: int, timeout_s: float = 90.0) -> list:
    """Poll until exactly n live agent pods are present; returns their names."""
    deadline = time.time() + timeout_s
    pods = []
    while time.time() < deadline:
        pods = _agent_pods()
        if len(pods) == n:
            return pods
        time.sleep(3)
    raise AssertionError(f"expected {n} live agent pods within {timeout_s}s; last: {pods}")


def _server_logs() -> str:
    proc = subprocess.run(
        ["kubectl", "logs", f"deploy/{FLEET_RELEASE}-cloacina-server",
         "-n", FLEET_NS, "--tail=400"],
        capture_output=True, text=True,
        check=False,
    )
    return proc.stdout + proc.stderr


def _pod_logs(pod: str, tail: int = 200) -> str:
    proc = subprocess.run(
        ["kubectl", "logs", pod, "-n", FLEET_NS, f"--tail={tail}"],
        capture_output=True, text=True,
        check=False,
    )
    return proc.stdout + proc.stderr


def _dump_diag(deploy: str, label: str) -> None:
    """Dump deployment + pod state and logs for a failing component. Called
    before the finally-block teardown so a rollout timeout isn't a black box
    (the cluster is deleted on exit, taking the pod logs with it)."""
    print(f"\n===== DIAGNOSTICS: {deploy} (-l {label}) =====", flush=True)
    subprocess.run(["kubectl", "get", "pods", "-l", label, "-n", FLEET_NS, "-o", "wide"], check=False)
    subprocess.run(["kubectl", "describe", "deploy", deploy, "-n", FLEET_NS], check=False)
    subprocess.run(["kubectl", "describe", "pods", "-l", label, "-n", FLEET_NS], check=False)
    print("----- current logs -----", flush=True)
    subprocess.run(["kubectl", "logs", "-l", label, "-n", FLEET_NS,
                    "--tail=200", "--all-containers=true"], check=False)
    print("----- previous logs (if the container restarted) -----", flush=True)
    subprocess.run(["kubectl", "logs", "-l", label, "-n", FLEET_NS,
                    "--tail=200", "--all-containers=true", "--previous"], check=False)
    print(f"===== END DIAGNOSTICS: {deploy} =====\n", flush=True)


def _wait_rollout_or_dump(deploy: str, label: str, timeout: str = "5m") -> None:
    """_wait_rollout, but on timeout dump pod diagnostics before re-raising."""
    try:
        wait_rollout(deploy, FLEET_NS, timeout=timeout)
    except subprocess.CalledProcessError:
        _dump_diag(deploy, label)
        raise


def _wait_exec(home: Path, exec_id: str, timeout_s: float = 120.0) -> str | None:
    """Wait until the execution ends. Returns the last status, so the caller
    can print the logs of the server before it fails."""
    status = None

    def ended() -> bool:
        nonlocal status
        status = execution_status(home, exec_id, check=False)
        return status in ENDED

    wait_until(ended, timeout_s, interval_s=2.0)
    return status


@helm()
@angreal.command(
    name="fleet",
    about="end-to-end containerized fleet on kind (server + compiler + N agents, in-flight reclaim)",
    when_to_use=[
        "validating the execution-agent fleet in a real k8s topology",
        "confirming compiler->agent->reconcile closes in-cluster",
        "proving dead-agent in-flight reclaim (kill the executing agent)",
    ],
    when_not_to_use=["unit testing", "running without docker/kind"],
)
def helm_fleet():
    require_tool("docker", "install Docker Desktop or colima")
    require_tool("kind", "sudo port install kind  # or brew install kind")
    require_tool("kubectl", "sudo port install kubectl")
    require_tool("helm", "sudo port install kubernetes-helm")

    cluster = kind_cluster_name()
    print(f"\n=== cloacina fleet e2e ({cluster}) ===\n")

    fwd = None
    home = Path(tempfile.mkdtemp(prefix="fleet-k8s-"))
    try:
        # 1. Build cloacinactl (host driver) + the three images.
        print("\n--- 1. Build cloacinactl + server/agent/compiler images ---\n")
        build_binaries("cloacinactl")
        run(["docker", "build", "-t", SERVER_IMG, "-f", str(REPO_ROOT / "Dockerfile"), str(REPO_ROOT)])
        run(["docker", "build", "-t", AGENT_IMG, "-f", str(REPO_ROOT / "docker" / "Dockerfile.agent"), str(REPO_ROOT)])
        run(["docker", "build", "-t", COMPILER_IMG, "-f", str(REPO_ROOT / "docker" / "Dockerfile.compiler"), str(REPO_ROOT)])

        # 2. Cluster + load all three images.
        print("\n--- 2. kind cluster + load images ---\n")
        run(["kind", "create", "cluster", "--name", cluster, "--wait", "120s"])
        for img in (SERVER_IMG, AGENT_IMG, COMPILER_IMG):
            run(["kind", "load", "docker-image", img, "--name", cluster])

        # 3. Namespace + bootstrap-key secret (shared by server + agents + ctl).
        print("\n--- 3. namespace + bootstrap secret ---\n")
        run(["kubectl", "create", "namespace", FLEET_NS])
        run([
            "kubectl", "create", "secret", "generic", "fleet-bootstrap",
            "-n", FLEET_NS, f"--from-literal=key={FLEET_BOOTSTRAP_KEY}",
        ])

        # 4. Install the server chart: bundled postgres, fleet executor, known key.
        print("\n--- 4. helm install server (default executor = fleet) ---\n")
        run(["helm", "dependency", "update", str(CHART_DIR)])
        values = home / "server-values.yaml"
        values.write_text(
            "image:\n"
            f"  repository: {SERVER_IMG.split(':')[0]}\n"
            f"  tag: {SERVER_IMG.split(':')[1]}\n"
            "  pullPolicy: Never\n"
            "postgresql:\n"
            "  enabled: true\n"
            "  auth:\n"
            "    username: cloacina\n"
            "    password: cloacina\n"
            "    database: cloacina\n"
            # CLOACINA-T-1069: bundled Postgres is closed to other pods; the
            # compiler of this test is one of them.
            "  networkPolicy:\n"
            "    from:\n"
            "      - podSelector:\n"
            "          matchLabels:\n"
            "            app: cloacina-compiler\n"
            "apiKeySecretRef:\n"
            "  name: fleet-bootstrap\n"
            "  key: key\n"
            # CLOACINA-T-1075: this test deploys its own agents.
            "fleet:\n"
            "  externalAgents: true\n"
            "server:\n"
            "  extraEnv:\n"
            "    - name: CLOACINA_DEFAULT_EXECUTOR\n"
            '      value: "fleet"\n'
            # Aggressive liveness (CLOACINA-T-0639) so the reclaim step doesn't
            # wait the default 45-60s: dead-after = 5s x 2 = 10s. Also exercises
            # the new --agent-heartbeat-interval-s / --agent-liveness-misses
            # config end-to-end.
            "    - name: CLOACINA_AGENT_HEARTBEAT_INTERVAL_S\n"
            '      value: "5"\n'
            "    - name: CLOACINA_AGENT_LIVENESS_MISSES\n"
            '      value: "2"\n'
            # CLOACINA-T-1069: the API port is closed to other pods; the
            # agents of this test are one of them.
            "  networkPolicy:\n"
            "    from:\n"
            "      - podSelector:\n"
            "          matchLabels:\n"
            "            app: cloacina-agent\n"
        )
        run([
            "helm", "install", FLEET_RELEASE, str(CHART_DIR),
            "--namespace", FLEET_NS,
            "-f", str(values),
            "--wait", "--timeout=8m",
        ])
        wait_rollout(f"{FLEET_RELEASE}-cloacina-server", FLEET_NS, timeout="5m")

        # 5. Compiler + agents (after server migrated the DB + is ready).
        print("\n--- 5. deploy compiler + agents ---\n")
        _kubectl_apply_stdin(_compiler_manifest())
        _wait_rollout_or_dump("cloacina-compiler", "app=cloacina-compiler", timeout="5m")
        _kubectl_apply_stdin(_agent_manifest())
        _wait_rollout_or_dump("cloacina-agent", "app=cloacina-agent", timeout="3m")

        # 6. Port-forward the server so host cloacinactl can drive it.
        print("\n--- 6. port-forward + configure cloacinactl ---\n")
        fwd = subprocess.Popen(
            ["kubectl", "port-forward", f"svc/{FLEET_RELEASE}-cloacina-server",
             f"{FLEET_FWD_PORT}:8080", "-n", FLEET_NS],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        time.sleep(4)
        base = f"http://127.0.0.1:{FLEET_FWD_PORT}"
        set_profile(home, base, FLEET_BOOTSTRAP_KEY)

        # 7. Upload + compile both fixtures (rewritten to the compiler's baked
        # workspace path). The cold build pulls ~100 deps; warm cache → ~15s.
        print("\n--- 7. upload + compile workflows (cold build can take minutes) ---\n")
        _upload_and_compile(home, "compiler-happy-rust")
        print("  ok: compiler-happy-rust compiled in-cluster")
        _upload_and_compile(home, "fleet-slow-rust")
        print("  ok: fleet-slow-rust compiled in-cluster")

        # 8. Happy path — workflow runs on an agent and reconciles (multi-agent:
        # FLEET_AGENT_REPLICAS agents are up).
        print("\n--- 8. run workflow on the fleet (happy path) ---\n")
        exec_id = run_workflow(home, "compiler_happy_workflow")
        print(f"  triggered execution: {exec_id}")
        status = _wait_exec(home, exec_id)
        if status != "Completed":
            print(_server_logs())
            raise AssertionError(f"fleet execution ended {status!r}, expected Completed")
        if "agent reported result" not in _server_logs():
            print(_server_logs())
            raise AssertionError("no 'agent reported result' in server log — task did not run on the fleet")
        print("  ok: workflow executed on an agent + reconciled (Completed)")

        # 9. True in-flight reclaim (CLOACINA-T-0638). Run a long task on the fleet,
        # find which agent ACTUALLY executes it, kill that pod, and assert the
        # server reclaims the orphaned in-flight work onto a surviving agent
        # where it completes.
        #
        # Both agents stay live (no scale-down): scaling down races the server's
        # agent registry, which lags k8s pod termination by the heartbeat
        # timeout, so the fleet executor can still dispatch to the dying pod. We
        # identify the executor instead — the agent logs the slow package's
        # cdylib registration when it dlopens it to run — and the OTHER agent is
        # a genuinely-live survivor for the reclaim to land on.
        print("\n--- 9. in-flight reclaim: kill the executing agent ---\n")
        # With the aggressive liveness config above (dead-after ~10s), detection
        # is fast, so the re-run dominates; 45s leaves comfortable margin between
        # the kill (~10-15s in) and the agent finishing on its own.
        SLEEP_SECONDS = 45
        agents = _wait_agent_pods(FLEET_AGENT_REPLICAS)
        assert len(agents) >= 2, f"need >=2 live agents for reclaim, got {agents}"
        print(f"  live agents: {agents}")

        exec_id = run_workflow(home, "fleet_slow_workflow", context={"sleep_seconds": SLEEP_SECONDS})
        print(f"  triggered slow execution: {exec_id}")

        # Identify the executor: the pod whose log shows it loaded fleet-slow-rust
        # (only the agent that claimed the work receives + dlopens the cdylib).
        # A fleet workflow execution stays "Pending" while running, so the pod log
        # is the reliable "this agent is executing it" signal.
        deadline = time.time() + 90
        executor = None
        while time.time() < deadline and not executor:
            st = execution_status(home, exec_id, check=False)
            if st in ENDED:
                _, body, _ = cloacinactl(home, "-o", "json", "execution", "status", exec_id, check=False)
                print(f"\n===== SLOW TASK {st} BEFORE KILL — execution status =====", flush=True)
                print(body, flush=True)
                _dump_diag("cloacina-agent", "app=cloacina-agent")
                print(_server_logs(), flush=True)
                raise AssertionError(
                    f"slow task reached {st} before the executing agent could be killed "
                    "(expected it to still be running) — see diagnostics above"
                )
            for pod in _agent_pods():
                if "fleet-slow-rust" in _pod_logs(pod):
                    executor = pod
                    break
            if not executor:
                time.sleep(2)
        if not executor:
            _dump_diag("cloacina-agent", "app=cloacina-agent")
            print(_server_logs(), flush=True)
            raise AssertionError(
                "no agent picked up the slow task within 90s (no 'fleet-slow-rust' in any "
                "agent log) — dispatch may be stuck; see diagnostics above"
            )
        survivors = [p for p in _agent_pods() if p != executor]
        assert survivors, f"no surviving agent to reclaim onto (agents={_agent_pods()})"
        print(f"  slow task is executing on {executor}; survivor(s): {survivors}")

        # Regression guard for the observability fix: the fleet executor marks the
        # workflow execution Running on dispatch (it used to read Pending the whole
        # run). It's executing now, so status must be Running.
        deadline = time.time() + 10
        while time.time() < deadline and execution_status(home, exec_id, check=False) != "Running":
            time.sleep(1)
        st = execution_status(home, exec_id, check=False)
        assert st == "Running", (
            f"expected execution status Running while the agent runs it, got {st!r} "
            "— fleet 'mark execution Running on dispatch' may have regressed"
        )
        print("  execution status is Running while in flight (observability fix OK)")

        # Kill the executing agent. k8s will spin up a replacement, but the
        # already-live survivor is what the reclaim targets.
        kill_t = time.time()
        run(["kubectl", "delete", "pod", executor, "-n", FLEET_NS, "--wait=false"])
        print(f"  killed executing agent {executor}; waiting for reclaim "
              f"(~detect 10-20s + {SLEEP_SECONDS}s re-run)")

        # Reclaim: the agent sweeper marks the killed agent dead (~10-20s with
        # the aggressive 5s×2 liveness config + the pod's SIGTERM grace), then
        # reassigns its
        # in-flight outbox row to a live agent which re-runs the slow task from
        # scratch and reports → the original rendezvous wakes → Completed.
        status = _wait_exec(home, exec_id, timeout_s=300.0)
        reclaim_secs = time.time() - kill_t
        logs = _server_logs()
        if status != "Completed":
            print(logs)
            raise AssertionError(f"post-reclaim execution ended {status!r}, expected Completed")
        if "reclaimed dead agent's in-flight work" not in logs:
            print(logs)
            raise AssertionError(
                "execution completed but server never logged the reclaim — the task may "
                "have completed on the executor before the kill (timing), not via reclaim"
            )
        # The slow path is the fleet rendezvous timing out at 300s then retrying.
        # We completed under 300s (or _wait_exec would have failed), but surface
        # it explicitly so a regression toward the timeout fallback is visible.
        if "agent result wait exceeded server-side timeout" in logs:
            print("  WARNING: a fleet rendezvous hit the 300s timeout fallback — "
                  "reclaim re-push may not be reaching the rendezvous promptly; investigate")
        print(f"  ok: in-flight work reclaimed onto a survivor — execution Completed "
              f"in {reclaim_secs:.0f}s after kill "
              f"(~detect + {SLEEP_SECONDS}s re-run; well under the 300s rendezvous ceiling)")

        print("\n✓ containerized fleet e2e passed (kind): happy path + in-flight reclaim")

    finally:
        stop_process(fwd)
        print(f"\n--- cleanup: kind delete cluster {cluster} ---\n")
        run(["kind", "delete", "cluster", "--name", cluster], check=False)
