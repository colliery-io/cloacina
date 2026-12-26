"""The world of the chapter "upgrade" (CLOACINA-T-1046).

It is the world of the publishing chapter (`world.PublishWorld`) with two
tenants, set up by `angreal test bdd upgrade` on a release before the build
under test, and the actions of a rolling upgrade in the order of the
compatibility promise (`reference/compatibility-promise`, "Upgrade order").

The driver applies the agents and the compilers itself (as `bdd publish`
without `--chart-actuator`), so it decides when each part rolls. The server
chart is installed at the previous release and upgraded with `helm upgrade`
and the same values file.

What the upgrade scenario sees is kept in `observed`; the check scenarios
judge it. A check whose evidence is not there raises `CannotJudge`.

Nothing here runs against a cluster until a method is called.
"""

from __future__ import annotations

import json
import subprocess
import threading
import time
import uuid
from pathlib import Path

from . import api_forward, upgrade_plan
from .suite import builds
from .world import AGENT_SECRET_KEY, PublishWorld

TENANTS = ("team_a", "team_b")
RUST_PACKAGE = "standing-rollup-rust"
RUST_WORKFLOW = "standing_rollup"
PY_PACKAGE = "standing-hold-py"
PY_WORKFLOW = "standing_hold"
PACKAGE_VERSION = "0.1.0"
# The version the previous release's cloacinactl publishes after the roll.
LATE_VERSION = "0.1.1"
SCHEDULE_INSTANCE = "upgrade_every_minute"
SCHEDULE_CRON = "* * * * *"
# The long task holds an agent across the server roll. The fixture's task
# times out at 900 s.
LONG_HOLD_SECONDS = 600
SHORT_HOLD_SECONDS = 15
MARK = "STANDING_MARK "
RUN_TAG_KEY = "run_once_tag"
SERVER_SELECTOR = "app.kubernetes.io/name=cloacina-server"
AGENT_SELECTOR = "app.kubernetes.io/name=cloacina-agent"
PROBE_POD = "upgrade-api-probe"
PROBE_IMAGE = "curlimages/curl:8.7.1"
TERMINAL = ("Completed", "Failed", "Cancelled")


def compiler_name(tenant):
    # A Kubernetes name allows no underscore; a schema name allows no hyphen.
    return "cloacina-compiler-" + tenant.replace("_", "-")


class Release:
    """One side of the upgrade: what runs it."""

    def __init__(self, *, label, version, server_repository, server_tag, agent_ref,
                 compiler_ref, compiler_dev_workspace, cloacinactl, chart):
        self.label = label  # the tag or the ref, as the report names it
        self.version = version  # the workspace version of that side
        self.server_repository = server_repository
        self.server_tag = server_tag
        self.agent_ref = agent_ref
        self.compiler_ref = compiler_ref
        # True for a compiler image that bakes its source (docker/Dockerfile.compiler):
        # the crates of a git ref are on no registry.
        self.compiler_dev_workspace = compiler_dev_workspace
        self.cloacinactl = Path(cloacinactl) if cloacinactl else None
        # A chart folder, or `oci://...` plus a version: (reference, version or None).
        self.chart = chart


class UpgradeWorld(PublishWorld):
    def __init__(self, *, previous, current, hostdir, values_path, plugin_interface,
                 newest_migration, mode="rolling", previous_values_path=None, **kwargs):
        super().__init__(**kwargs)
        self.tenants = TENANTS
        self.previous = previous
        self.current = current
        self.mode = mode
        self.hostdir = Path(hostdir)
        # The values of the build under test, and the values file of the
        # install of the previous release (the same file unless the previous
        # chart has fewer keys: upgrade_plan.previous_values).
        self.values_path = Path(values_path)
        self.previous_values_path = Path(previous_values_path or values_path)
        self.plugin_interface = plugin_interface
        self.newest_migration = newest_migration
        self.release_now = previous
        self.cloacinactl = previous.cloacinactl
        # What an agent of the previous release needs (upgrade_plan).
        self.agent_key_role = upgrade_plan.agent_key_role(previous.version)
        self.long_hold = upgrade_plan.long_hold_seconds(previous.version, LONG_HOLD_SECONDS)
        # tenant -> schedule id of the one-minute schedule
        self.schedule_ids = {}
        # tenant -> (execution id, tag) of the long task
        self.long_runs = {}
        # What the upgrade scenario saw, by check.
        self.observed = {}
        # The steps of the upgrade order, in the order they ran: (name, epoch).
        self.order = []
        self.workload_ready = False
        self.upgraded = False
        # The forward to one ready server pod, replaced when that pod goes
        # (`start_forward`). None: calls go to `base_url` as they are.
        self.forward = None
        # (epoch, method, path, error) of each API call retried on the connection.
        self.api_retries = []

    # -- the API through a forward that survives the roll ----------------------

    def ready_server_pods(self):
        return [p["name"] for p in self.server_pods() if p["ready"] and not p["deleting"]]

    def start_forward(self, local_port):
        """Forward `local_port` to one ready server pod, and keep it on a
        ready pod while the servers roll."""
        spawn = api_forward.kubectl_spawn(self._kube_env(), self.ns, local_port)
        self.forward = api_forward.PodForward(self.ready_server_pods, spawn)
        self.base_url = f"http://127.0.0.1:{local_port}"
        return self.forward

    def api(self, method, path, **kwargs):
        """The API call of the world, retried on a dropped connection for a
        bounded time with a new forward before each retry. An HTTP answer
        is never retried."""
        def retried(exc):
            self.api_retries.append((time.time(), method, path, repr(exc)[:200]))
            if self.forward is not None:
                self.forward.restart()

        return api_forward.call(lambda: PublishWorld.api(self, method, path, **kwargs),
                                method=method, on_retry=retried)

    def wait_api(self):
        """Before a `cloacinactl` call: the forward answers. The status is
        not judged here; the call that follows is."""
        self.api("GET", "/ready", key=self.bootstrap_key, expect=None)

    def ctl(self, *args, **kwargs):
        self.wait_api()
        return PublishWorld.ctl(self, *args, **kwargs)

    # -- small helpers --------------------------------------------------------

    def rows(self, sql):
        raw = self.psql(f"SELECT coalesce(json_agg(q), '[]'::json) FROM ({sql}) q")
        try:
            return json.loads(raw) if raw else []
        except ValueError:
            raise AssertionError(f"postgres did not answer with rows: {raw[:300]}") from None

    def step_done(self, name):
        self.order.append((name, time.time()))

    def status(self, tenant, execution):
        code, body = self.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                              key=self.keys[tenant], expect=None)
        return body.get("status") if code == 200 and isinstance(body, dict) else None

    def tasks(self, tenant, execution):
        code, body = self.api("GET", f"/v1/tenants/{tenant}/executions/{execution}/tasks",
                              key=self.keys[tenant], expect=None)
        if code != 200:
            return []
        if isinstance(body, list):
            return body
        if isinstance(body, dict):
            return body.get("items") or body.get("tasks") or []
        return []

    def start(self, tenant, workflow, **context):
        """Start a run by hand with a new tag. Returns (execution id, tag)."""
        tag = f"upgrade-{uuid.uuid4()}"
        context[RUN_TAG_KEY] = tag
        _, body = self.api("POST", f"/v1/tenants/{tenant}/workflows/{workflow}/execute",
                           key=self.keys[tenant], body={"context": context},
                           expect=(200, 201, 202))
        execution = body.get("execution_id") if isinstance(body, dict) else None
        assert execution, f"starting {workflow} in {tenant} gave no execution id: {str(body)[:200]}"
        return execution, tag

    def wait_ended(self, pairs, seconds):
        """pairs: [(tenant, execution)]. Waits until each has ended; returns
        {(tenant, execution): status}."""
        deadline = time.time() + seconds
        while True:
            statuses = {(t, e): self.status(t, e) for t, e in pairs}
            if all(s in TERMINAL for s in statuses.values()) or time.time() >= deadline:
                return statuses
            time.sleep(10)

    def marks(self, tenant):
        """tag -> [(pod, mark)] of the tenant's agent pods that run now."""
        proc = self.kubectl("logs", "-n", self.tenant_namespace(tenant), "-l", AGENT_SELECTOR,
                            "--all-containers=true", "--prefix", "--tail=-1",
                            "--max-log-requests=20", check=False)
        found = {}
        for line in (proc.stdout or "").splitlines():
            at = line.find(MARK)
            if at < 0:
                continue
            pod = line[:at].strip().strip("[]").split("/")[1] if "/" in line[:at] else "?"
            try:
                mark = json.loads(line[at + len(MARK):].strip())
            except ValueError:
                continue
            tag = mark.get(RUN_TAG_KEY)
            if tag:
                found.setdefault(tag, []).append((pod, mark))
        return found

    def server_pods(self):
        data = self.kubectl_json("get", "pods", "-n", self.ns, "-l", SERVER_SELECTOR)
        pods = []
        for pod in (data or {}).get("items", []):
            statuses = pod.get("status", {}).get("containerStatuses", [])
            pods.append({
                "name": pod["metadata"]["name"],
                "image": pod["spec"]["containers"][0]["image"],
                "ready": bool(statuses) and all(s.get("ready") for s in statuses),
                "deleting": bool(pod["metadata"].get("deletionTimestamp")),
                "restarts": sum(s.get("restartCount", 0) for s in statuses),
            })
        return pods

    def live_agents(self):
        """[(tenant, agent_version)] of the agents with a heartbeat in the
        last minute, from the roster table (the API does not show the
        release of an agent)."""
        return [(row.get("tenant_id"), row.get("agent_version")) for row in self.rows(
            "SELECT tenant_id, agent_version FROM cloacina_global.fleet_agents "
            "WHERE last_heartbeat_at > now() - interval '60 seconds'")]

    def health_version(self):
        code, body = self.api("GET", "/health", key=self.bootstrap_key, expect=None)
        return body.get("version") if code == 200 and isinstance(body, dict) else None

    # -- the compilers ------------------------------------------------------------

    def deploy_compiler(self, tenant, compiler_ref):
        """A compiler Deployment scoped to the tenant's schema, on the image
        of the release that runs now. With a published image it builds as a
        team's build does: crates from crates.io, no `--dev-workspace`."""
        release = self.release_now
        dev = release.compiler_dev_workspace
        target = "/workspace/target" if dev else "/cargo-target"
        container = {
            "name": "compiler",
            "image": compiler_ref,
            "imagePullPolicy": "IfNotPresent",
            "args": ["--bind", "0.0.0.0:9000",
                     "--database-url", self.db_url_incluster,
                     "--poll-interval-ms", "1000",
                     "--tenant-schema", tenant,
                     "--cargo-target-dir", target,
                     # Online: the default --frozen --offline needs a vendor dir.
                     "--cargo-flags-replace=build",
                     "--cargo-flags-replace=--release",
                     "--cargo-flags-replace=--lib"],
        }
        volumes = []
        if dev:
            container["env"] = [{"name": "CLOACINA_COMPILER_DEV_WORKSPACE", "value": "/workspace"}]
        else:
            container["volumeMounts"] = [{"name": "cargo-target", "mountPath": target}]
            volumes = [{"name": "cargo-target", "emptyDir": {}}]
        name = compiler_name(tenant)
        manifest = {
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": name, "namespace": self.ns},
            "spec": {
                "replicas": 1,
                "selector": {"matchLabels": {"app": name}},
                "template": {
                    # harness.k3s.E2E_CLIENT_LABEL: the values let it reach Postgres.
                    "metadata": {"labels": {"app": name, "cloacina-e2e-client": "true"}},
                    "spec": {"containers": [container], "volumes": volumes},
                },
            },
        }
        proc = subprocess.run(["kubectl", "apply", "-n", self.ns, "-f", "-"],
                              input=json.dumps(manifest), env=self._kube_env(),
                              text=True, capture_output=True, check=False)
        if proc.returncode != 0:
            raise AssertionError(f"failed to apply the compiler of {tenant}: {proc.stderr}")

    def scale_compilers(self, replicas):
        for tenant in self.tenants:
            self.kubectl("scale", f"deploy/{compiler_name(tenant)}", "-n", self.ns,
                         f"--replicas={replicas}")
        if replicas == 0:
            deadline = time.time() + 180
            while time.time() < deadline:
                data = self.kubectl_json("get", "pods", "-n", self.ns, "-l", "cloacina-e2e-client=true")
                left = [p["metadata"]["name"] for p in (data or {}).get("items", [])
                        if p["metadata"]["name"].startswith("cloacina-compiler-")]
                if not left:
                    return
                time.sleep(3)
            raise AssertionError(f"compiler pods still run after scaling to zero: {left}")

    # -- the workload ---------------------------------------------------------------

    def stage_previous(self, name, version=None):
        """A fixture as a team on the previous release writes it: the pins of
        that minor, and nothing that release does not have
        (upgrade_plan.previous_cargo_toml, previous_tasks_py)."""
        staged = self.stage_fixture(name, version=version)
        cargo = staged / "Cargo.toml"
        if cargo.exists():
            cargo.write_text(upgrade_plan.previous_cargo_toml(cargo.read_text(),
                                                              self.previous.version))
        for tasks in staged.rglob("tasks.py"):
            tasks.write_text(upgrade_plan.previous_tasks_py(tasks.read_text(),
                                                            self.previous.version))
        return staged

    def list_versions(self, tenant, name, *, key):
        """The versions list (CLOACINA-T-1018). A server before 0.13.0 has no
        such route: its package detail gives the one version it holds, with
        its build state, and that version is the one in service."""
        rows = PublishWorld.list_versions(self, tenant, name, key=key)
        if rows is not None or not upgrade_plan.before_first_rolling(self.release_now.version):
            return rows
        code, body = self.api("GET", f"/v1/tenants/{tenant}/workflows/{name}", key=key, expect=None)
        if code != 200 or not isinstance(body, dict):
            return []
        return [{"version": body.get("version"), "build_status": body.get("build_status"),
                 "build_error": body.get("build_error"), "active": True}]

    def publish_previous_packages(self, tenant):
        """The Rust and the Python package, published with the previous
        release's cloacinactl and built by its compiler. The Rust package
        pins the previous minor, as a team's package does."""
        rows = {}
        for package in (RUST_PACKAGE, PY_PACKAGE):
            existing = [r for r in (self.list_versions(tenant, package, key=self.keys[tenant]) or [])
                        if r.get("version") == PACKAGE_VERSION and r.get("build_status") == "success"]
            if existing:
                rows[package] = existing[0]
                continue
            staged = self.stage_previous(package)
            archive = self.pack(staged)
            code, out, err = self.publish_archive(archive, tenant=tenant, key=self.keys[tenant])
            assert code == 0, f"publishing {package} to {tenant} failed: {err or out}"
            row = self.wait_build_status(tenant, package, {"success", "failed"},
                                         key=self.keys[tenant], version=PACKAGE_VERSION,
                                         timeout_s=1800)
            assert row.get("build_status") == "success", (
                f"{package} did not build in {tenant}: {builds.error_text(row.get('build_error'))}")
            rows[package] = row
        return rows

    def make_schedule(self, tenant):
        path = f"/v1/tenants/{tenant}/workflows/{RUST_WORKFLOW}/instances"
        code, body = self.api("GET", f"{path}/{SCHEDULE_INSTANCE}", key=self.keys[tenant], expect=None)
        if code != 200:
            _, body = self.api("POST", path, key=self.keys[tenant],
                               body={"instance_name": SCHEDULE_INSTANCE, "cron": SCHEDULE_CRON,
                                     "params": {}},
                               expect=(200, 201))
        schedule_id = (body or {}).get("id") or (body or {}).get("schedule_id")
        assert schedule_id, f"the schedule of {tenant} has no id: {str(body)[:200]}"
        self.schedule_ids[tenant] = schedule_id
        return schedule_id

    def fires(self, tenant):
        """The fire times (epoch seconds) the one-minute schedule recorded,
        with the status of each run."""
        return self.rows(
            "SELECT extract(epoch FROM se.scheduled_time)::bigint AS fired, we.status "
            f"FROM {tenant}.schedule_executions se "
            f"LEFT JOIN {tenant}.workflow_executions we ON we.id = se.workflow_execution_id "
            f"WHERE se.schedule_id = '{self.schedule_ids[tenant]}' ORDER BY se.scheduled_time")

    # -- the upgrade order ----------------------------------------------------------

    def backup(self, as_documented=False):
        """`pg_dump -Fc` of the deployment's database, to the run's folder.
        `as_documented`: the command of the Kubernetes how-to for the bundled
        PostgreSQL, as it is written there (no password: the socket in the
        pod)."""
        out = self.hostdir / "pre-upgrade.dump"
        if as_documented:
            cmd = ["kubectl", "-n", self.ns, "exec", f"deploy/{self.release}-postgresql", "--",
                   "pg_dump", "-Fc", "-U", "cloacina", "-d", "cloacina"]
        else:
            cmd = ["kubectl", "exec", self._postgres_target(), "-n", self.ns, "--", "env",
                   "PGPASSWORD=cloacina", "pg_dump", "-Fc", "-U", "cloacina", "-d", "cloacina"]
        with open(out, "wb") as handle:
            proc = subprocess.run(cmd, env=self._kube_env(), stdout=handle, stderr=subprocess.PIPE,
                                  check=False)
        size = out.stat().st_size
        assert proc.returncode == 0 and size > 0, (
            f"pg_dump exited {proc.returncode} with {size} bytes: {proc.stderr.decode()[:300]}")
        self.observed["backup_bytes"] = size
        return size

    def start_probe(self):
        """A pod that asks the server Service for /ready once a second and
        prints `<epoch> <status>`, so the check sees whether the API answered
        through the roll."""
        url = f"http://{self.release}-cloacina-server:8080/ready"
        script = ("while true; do echo \"$(date +%s) $(curl -s -o /dev/null -w '%{http_code}' "
                  f"--max-time 2 {url})\"; sleep 1; done")
        manifest = {
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": PROBE_POD, "namespace": self.ns,
                         "labels": {"cloacina-e2e-client": "true"}},
            "spec": {"restartPolicy": "Never", "containers": [{
                "name": "probe", "image": PROBE_IMAGE, "command": ["sh", "-c", script]}]},
        }
        self.kubectl("delete", "pod", PROBE_POD, "-n", self.ns, "--ignore-not-found", "--wait=true",
                     check=False)
        proc = subprocess.run(["kubectl", "apply", "-f", "-"], input=json.dumps(manifest),
                              env=self._kube_env(), text=True, capture_output=True, check=False)
        if proc.returncode != 0:
            raise AssertionError(f"failed to start the API probe: {proc.stderr}")
        self.kubectl("wait", "--for=condition=Ready", f"pod/{PROBE_POD}", "-n", self.ns,
                     "--timeout=120s")

    def probe_lines(self):
        proc = self.kubectl("logs", PROBE_POD, "-n", self.ns, "--tail=-1", check=False)
        return (proc.stdout or "").splitlines()

    def roll_servers(self):
        """`helm upgrade` of the server chart of the build under test with the
        values file of the install, the image of the build under test. The
        chart rolls one replica at a time (maxSurge 1, maxUnavailable 0).
        Watches the pods and keeps the log of each previous replica."""
        old = [p["name"] for p in self.server_pods()]
        assert len(old) >= 2, f"{len(old)} server replica(s) before the roll; the chapter needs 2"
        logs = {}
        followers = []
        for pod in old:
            path = self.hostdir / f"server-log-{pod}.txt"
            handle = open(path, "w")
            followers.append((subprocess.Popen(
                ["kubectl", "logs", "-f", pod, "-n", self.ns, "--timestamps"], env=self._kube_env(),
                stdout=handle, stderr=subprocess.STDOUT), handle))
            logs[pod] = path
        samples = []
        stop = threading.Event()

        def watch():
            while not stop.is_set():
                try:
                    samples.append((time.time(), self.server_pods()))
                except Exception as exc:  # noqa: BLE001 - a lost sample is noted, not fatal
                    samples.append((time.time(), f"error: {exc}"))
                stop.wait(2)

        watcher = threading.Thread(target=watch, daemon=True)
        started = time.time()
        watcher.start()
        try:
            proc = subprocess.run(
                ["helm", "upgrade", self.release, str(self.current.chart[0]), "-n", self.ns,
                 "-f", str(self.values_path),
                 "--set", f"image.repository={self.current.server_repository}",
                 "--set", f"image.tag={self.current.server_tag}",
                 "--wait", "--timeout=15m"],
                env=self._kube_env(), capture_output=True, text=True, check=False)
            self.kubectl("rollout", "status", f"deploy/{self.release}-cloacina-server", "-n",
                         self.ns, "--timeout=10m", check=False)
        finally:
            stop.set()
            watcher.join(timeout=10)
            for follower, handle in followers:
                if follower.poll() is None:
                    follower.terminate()
                handle.close()
        ended = time.time()
        self.observed["roll"] = {
            "started": started, "ended": ended, "old_pods": old, "samples": samples,
            "logs": {pod: Path(path).read_text(errors="replace") for pod, path in logs.items()},
            "helm": (proc.returncode, (proc.stdout or "")[-1500:], (proc.stderr or "")[-1500:]),
        }
        assert proc.returncode == 0, f"helm upgrade failed: {proc.stderr[-1500:]}"
        self.release_now = self.current
        # Each previous pod is gone: the forward moves to a pod of the build.
        if self.forward is not None:
            self.forward.check()
        self.wait_api()

    def start_new_compilers(self):
        for tenant in self.tenants:
            self.deploy_compiler(tenant, self.current.compiler_ref)
        for tenant in self.tenants:
            self.kubectl("rollout", "status", f"deploy/{compiler_name(tenant)}", "-n", self.ns,
                         "--timeout=10m")

    def roll_agents(self):
        for tenant in self.tenants:
            ns = self.tenant_namespace(tenant)
            self.kubectl("set", "image", "deploy/cloacina-agent",
                         f"cloacina-agent={self.current.agent_ref}", "-n", ns)
        for tenant in self.tenants:
            self.kubectl("rollout", "status", "deploy/cloacina-agent", "-n",
                         self.tenant_namespace(tenant), "--timeout=10m")
        deadline = time.time() + 300
        live = []
        while time.time() < deadline:
            live = self.live_agents()
            if all(any(t == tenant and v == self.current.version for t, v in live)
                   for tenant in self.tenants):
                return live
            time.sleep(5)
        raise AssertionError(f"not every tenant has an agent of {self.current.version} "
                             f"with a heartbeat: {live}")

    def stop_probe(self):
        self.kubectl("delete", "pod", PROBE_POD, "-n", self.ns, "--ignore-not-found", check=False)

    # -- the full stop (CLOACINA-T-1368) ---------------------------------------------
    #
    # The steps of "The upgrade from 0.12 to 0.13.0" in
    # docs/src/content/docs/how-to/service/deploying-to-kubernetes.md, with the
    # names of this deployment. The compilers of the driver stand for the
    # chart's compiler and the compilers an operator runs: no chart compiler
    # is rendered here.

    def server_deployment(self):
        return f"deployment/{self.release}-cloacina-server"

    def stop_everything(self):
        """Uploads stop (the driver makes none until the compilers are back),
        then the server Deployment and each compiler to zero; waits until no
        server pod runs."""
        self.observed["long_status_at_stop"] = {
            tenant: self.status(tenant, execution)
            for tenant, (execution, _t) in self.long_runs.items()}
        self.observed["down_start"] = time.time()
        self.kubectl("-n", self.ns, "scale", self.server_deployment(), "--replicas=0")
        self.scale_compilers(0)
        selector = f"app.kubernetes.io/name=cloacina-server,app.kubernetes.io/instance={self.release}"
        waited = self.kubectl("-n", self.ns, "wait", "--for=delete", "pod", "-l", selector,
                              "--timeout=5m", check=False)
        left = [p["name"] for p in self.server_pods()]
        self.observed["stop"] = {"wait": (waited.returncode, (waited.stdout or waited.stderr)[-300:]),
                                 "stopped_at": time.time(), "left": left}
        assert not left, f"server pods still run after the scale to zero: {left}"

    def old_values_refused(self):
        """`helm template` of the chart of the build under test with the
        values of the previous release. Returns (exit code, the end of its
        error)."""
        proc = subprocess.run(
            ["helm", "template", self.release, str(self.current.chart[0]), "-n", self.ns,
             "-f", str(self.previous_values_path)],
            env=self._kube_env(), capture_output=True, text=True, check=False)
        return proc.returncode, (proc.stderr or "")[-600:]

    def helm_upgrade_current(self, *extra):
        """`helm upgrade` to the chart of the build under test with its
        values and the image of the build under test."""
        proc = subprocess.run(
            ["helm", "upgrade", self.release, str(self.current.chart[0]), "-n", self.ns,
             "-f", str(self.values_path),
             "--set", f"image.repository={self.current.server_repository}",
             "--set", f"image.tag={self.current.server_tag}",
             *extra, "--wait", "--timeout", "15m"],
            env=self._kube_env(), capture_output=True, text=True, check=False)
        return proc.returncode, (proc.stdout or "")[-1500:], (proc.stderr or "")[-1500:]

    def upgrade_chart_stopped(self):
        """Step 4: the chart of the build under test, compilers kept at zero."""
        started = time.time()
        code, out, err = self.helm_upgrade_current("--set", "compiler.replicaCount=0")
        self.observed["helm_full_stop"] = {"code": code, "out": out, "err": err,
                                           "started": started, "ended": time.time()}
        assert code == 0, f"helm upgrade failed: {err}"

    def wait_first_start(self):
        """Step 5: the server Deployment is rolled out and ready; the log of
        its pods shows the move of the global tables and the end of the
        tenant migrations."""
        self.kubectl("-n", self.ns, "rollout", "status", self.server_deployment(),
                     "--timeout=15m")
        ready_at = time.time()
        proc = self.kubectl("-n", self.ns, "logs", "-l",
                            f"app.kubernetes.io/instance={self.release},"
                            "app.kubernetes.io/component=server",
                            "--tail=-1", "--prefix", "--max-log-requests=10", check=False)
        found = upgrade_plan.first_start_lines(proc.stdout or "")
        self.observed["first_start"] = {"ready_at": ready_at, "lines": found,
                                        "pods": self.server_pods()}
        self.release_now = self.current
        if self.forward is not None:
            self.forward.check()
        self.wait_api()

    def compilers_back(self):
        """Step 6: the chart's own compiler count again (the same `helm
        upgrade` without the zero), then the compilers of the build under
        test."""
        code, _out, err = self.helm_upgrade_current()
        assert code == 0, f"helm upgrade (compilers back) failed: {err}"
        self.start_new_compilers()

    def rekey_agents(self):
        """Step 7, first part, for agents an operator runs: a key of the role
        `agent` for each, in its Secret, and the agents started again on
        their own image. Before 0.13.0 an agent key had the role `read`
        (upgrade_plan.agent_key_role); 0.13.0 gives `agent.act` to the role
        `agent` only. Returns the agents with a heartbeat just before."""
        before = self.live_agents()
        for tenant in self.tenants:
            ns = self.tenant_namespace(tenant)
            _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                                  body={"name": f"agent:{tenant}:bdd-driver-{uuid.uuid4().hex[:8]}",
                                        "role": "agent"},
                                  expect=(200, 201))
            secret = {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
                      "metadata": {"name": "cloacina-agent-key", "namespace": ns,
                                   "labels": {"cloacina.managed": "true"}},
                      "stringData": {AGENT_SECRET_KEY: created["key"]}}
            # The key travels on stdin, never on a command line.
            proc = subprocess.run(["kubectl", "apply", "-f", "-"], input=json.dumps(secret),
                                  env=self._kube_env(), text=True, capture_output=True,
                                  check=False)
            if proc.returncode != 0:
                raise AssertionError(f"failed to write the agent key of {tenant}: {proc.stderr}")
            self.kubectl("-n", ns, "rollout", "restart", "deployment/cloacina-agent")
        for tenant in self.tenants:
            self.kubectl("-n", self.tenant_namespace(tenant), "rollout", "status",
                         "deployment/cloacina-agent", "--timeout=10m")
        self.agent_key_role = "agent"
        return before

    def catchup_policy(self, tenant):
        rows = self.rows(f"SELECT catchup_policy FROM {tenant}.schedules "
                         f"WHERE id = '{self.schedule_ids[tenant]}'")
        return (rows or [{}])[0].get("catchup_policy") or "skip"
