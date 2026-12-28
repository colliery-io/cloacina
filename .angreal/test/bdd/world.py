"""The world the publishing behaviour-spec steps act on (CLOACINA-T-1026).

Holds the live deployment and the primitives the steps call: the HTTP API with
a chosen key, `cloacinactl` on the host, fixture staging, packing and
publishing, and `kubectl`. It carries state between steps of one scenario (the
packages published, the executions started) and clears it between scenarios.

Nothing in this file runs against a cluster until a method is called; the dry
run never constructs a live `PublishWorld`.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

from .suite import builds, rollout, workload

# The two tenants. A schema name allows no hyphen (schema_validation.rs), so
# `team_a`, not `team-a`.
TENANTS = ("team_a", "team_b")
# The statuses of a run that ended.
TERMINAL = ("Completed", "Failed", "Cancelled")
AGENT_SECRET_KEY = "api-key"  # the key inside the actuator-made agent Secret
# The tenant's environment Secret, optional, as the actuator names it for
# each agent (`TENANT_ENV_SECRET_NAME`, CLOACINA-T-1290).
TENANT_ENV_FROM = {"secretRef": {"name": workload.TENANT_ENV_SECRET, "optional": True}}

# The compiler image the cluster pulls. Built from docker/Dockerfile.compiler.
# A wait for a build prints one line each time this many seconds pass.
BUILD_PROGRESS_S = 300

COMPILER_SRC_IMAGES = ("cloacina-compiler:latest", "docker-compiler:latest",
                       "cloacina-demo-fleet-compiler:latest")


class PublishWorld:
    # `--build-timeout-s` of the compilers `deploy_compiler` applies. None:
    # the compiler's default. The standing world has its own.
    compiler_build_timeout_s = None
    # `--build-rlimit-mem` of the same compilers. None: the compiler's default.
    compiler_build_rlimit_mem = None

    def __init__(self, *, project_root, kubeconfig, release, namespace,
                 bootstrap_key, secret_kek, tag):
        self.root = Path(project_root)
        self.kubeconfig = Path(kubeconfig)
        self.release = release
        self.ns = namespace
        self.bootstrap_key = bootstrap_key
        self.secret_kek = secret_kek
        self.tag = tag
        # The tenants of this deployment. A world with more tenants (the
        # standing workload, CLOACINA-T-1107) sets its own list.
        self.tenants = TENANTS
        self.base_url = None
        self.home = Path(tempfile.mkdtemp(prefix="bdd-publish-home-"))
        # cargo honours CARGO_TARGET_DIR, so the driver does too: a worktree can
        # share one target folder with other checkouts.
        target = Path(os.environ.get("CARGO_TARGET_DIR") or (self.root / "target"))
        self.cloacinactl = target / "debug" / "cloacinactl"
        self.db_url_incluster = (
            f"postgres://cloacina:cloacina@{release}-postgresql:5432/cloacina"
        )
        # True when the server's actuator makes each tenant's compiler
        # (`--chart-actuator`); the driver then applies no compiler manifest.
        self.chart_compilers = False
        # The role of the key `deploy_agent` makes. A world of an older
        # release sets its own (upgrade_plan.agent_key_role).
        self.agent_key_role = "agent"
        # Per-tenant write keys, filled by provision_tenants.
        self.keys = {}
        # Per-tenant admin keys (a team's own admin), filled by provision_tenants.
        self.admin_keys = {}
        # Per-scenario scratch, cleared by begin_scenario.
        self.scratch = {}
        self.result = None

    # -- scenario lifecycle ------------------------------------------------

    def begin_scenario(self, result):
        self.result = result
        self.scratch = {}

    def end_scenario(self, result):
        self.result = None

    def note(self, fact):
        """Record an observed fact on the running scenario's result."""
        if self.result is not None:
            self.result.facts.append(fact)

    # -- HTTP API ----------------------------------------------------------

    def api(self, method, path, *, key, body=None, tenant_header=None, expect=None):
        """Call the server with `key`. Returns (status, parsed-or-text)."""
        url = f"{self.base_url}{path}"
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(url, data=data, method=method)
        req.add_header("Authorization", f"Bearer {key}")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                raw, code = resp.read().decode(), resp.status
        except urllib.error.HTTPError as exc:
            raw, code = exc.read().decode(), exc.code
        if expect is not None and code not in expect:
            raise AssertionError(f"{method} {path} -> {code} (expected {expect}); {raw[:300]}")
        try:
            return code, (json.loads(raw) if raw else None)
        except json.JSONDecodeError:
            return code, raw

    # -- cloacinactl on the host ------------------------------------------

    def ctl(self, *args, key=None, tenant=None, check=True):
        """Run `cloacinactl` against the deployment. Returns (code, out, err)."""
        cmd = [str(self.cloacinactl), "--home", str(self.home),
               "--server", self.base_url, "--api-key", key or self.bootstrap_key]
        if tenant:
            cmd += ["--tenant", tenant]
        cmd += list(args)
        proc = subprocess.run(cmd, cwd=str(self.root), capture_output=True, text=True, check=False)
        if check and proc.returncode != 0:
            raise AssertionError(
                f"{' '.join(cmd)} exited {proc.returncode}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
            )
        return proc.returncode, proc.stdout, proc.stderr

    def build_cloacinactl(self):
        subprocess.run(["cargo", "build", "--bin", "cloacinactl"], cwd=str(self.root), check=True)

    # -- fixtures ----------------------------------------------------------

    def stage_fixture(self, name, *, version=None, patch_crates=False):
        """Copy a fixture into a fresh dir under $home, optionally rewriting its
        version, and — for a Rust fixture built on the host — injecting a
        `[patch.crates-io]` so its version deps resolve against this checkout's
        unpublished crates (the same patch the compiler's `--dev-workspace`
        does in the cluster). Returns the staged directory.
        """
        src = self.root / "examples" / "fixtures" / name
        dst = self.home / f"staged-{name}-{version or 'v'}-{os.urandom(3).hex()}"
        subprocess.run(["cp", "-R", str(src), str(dst)], check=True)
        if version is not None:
            for rel in ("package.toml", "Cargo.toml"):
                f = dst / rel
                if f.exists():
                    f.write_text(f.read_text().replace('version = "0.1.0"', f'version = "{version}"'))
            tasks = dst / "workflow" / name.replace("-", "_").replace("_py", "") / "tasks.py"
            # Python version marker lives in tasks.py as PACKAGE_VERSION = "...".
            for py in dst.rglob("tasks.py"):
                txt = py.read_text()
                if "PACKAGE_VERSION" in txt:
                    py.write_text(re.sub(r'PACKAGE_VERSION = "[^"]*"',
                                         f'PACKAGE_VERSION = "{version}"', txt))
        if patch_crates:
            self._inject_dev_patch(dst / "Cargo.toml")
        return dst

    def _inject_dev_patch(self, cargo_toml):
        """Append `[patch.crates-io]` mapping cloacina-* to this checkout's
        crates, so a host `cargo build` of a version-dep fixture resolves the
        unpublished crates. Mirrors the compiler's --dev-workspace."""
        if not cargo_toml.exists():
            return
        crates = self.root / "crates"
        lines = ["", "[patch.crates-io]"]
        for entry in sorted(crates.iterdir()):
            manifest = entry / "Cargo.toml"
            if manifest.exists():
                m = re.search(r'(?m)^\s*name\s*=\s*"([^"]+)"', manifest.read_text())
                if m:
                    lines.append(f'{m.group(1)} = {{ path = "{entry}" }}')
        cargo_toml.write_text(cargo_toml.read_text() + "\n".join(lines) + "\n")

    def pack(self, staged_dir):
        """Pack a staged fixture into a .cloacina archive on the host. Returns the path."""
        out = self.home / f"{staged_dir.name}.cloacina"
        self.ctl("package", "pack", str(staged_dir), "--out", str(out))
        return out

    def publish_archive(self, archive, *, tenant, key):
        """Upload a packed archive to a tenant. Returns (code, out, err)."""
        return self.ctl("package", "upload", str(archive), key=key, tenant=tenant, check=False)

    # -- kubectl / diagnostics --------------------------------------------

    def _kube_env(self):
        env = os.environ.copy()
        env["KUBECONFIG"] = str(self.kubeconfig)
        return env

    def kubectl(self, *args, check=True, capture=True):
        proc = subprocess.run(["kubectl", *args], env=self._kube_env(),
                              capture_output=capture, text=True, check=False)
        if check and proc.returncode != 0:
            raise AssertionError(f"kubectl {' '.join(args)} failed: {proc.stderr}")
        return proc

    def kubectl_json(self, *args):
        proc = self.kubectl(*args, "-o", "json", check=False)
        if proc.returncode != 0:
            return None
        try:
            return json.loads(proc.stdout)
        except json.JSONDecodeError:
            return None

    def tenant_namespace(self, tenant):
        # Python port of actuator::kubernetes::tenant_namespace for a schema
        # name that is already a valid DNS label (lowercase, [a-z0-9_]).
        seg = re.sub(r"[^a-z0-9]+", "-", tenant.lower()).strip("-") or "unnamed"
        return f"cloacina-tenant-{seg}"

    def _postgres_target(self):
        """A `kubectl exec` target for the chart's bundled postgres."""
        probe = self.kubectl("get", f"deploy/{self.release}-postgresql", "-n", self.ns, check=False)
        if probe.returncode == 0:
            return f"deploy/{self.release}-postgresql"
        pod = self.kubectl("get", "pods", "-n", self.ns, "-l",
                           "app.kubernetes.io/name=postgresql",
                           "-o", "jsonpath={.items[0].metadata.name}", check=False).stdout.strip()
        if not pod:
            raise AssertionError("no postgres pod found for the deployment")
        return pod

    def psql(self, sql):
        """Run one SQL statement in the deployment's postgres, return stdout.

        Used only to read an execution's stored context (which version ran a
        task), for which the API exposes no field — the same channel the e2e
        compiler and leader lanes use.
        """
        target = self._postgres_target()
        proc = self.kubectl("exec", target, "-n", self.ns, "--",
                            "env", "PGPASSWORD=cloacina", "psql", "-U", "cloacina",
                            "-d", "cloacina", "-tAc", sql, check=False)
        return (proc.stdout or "").strip()

    def execution_context(self, tenant, execution_id):
        """The stored context of an execution, as a dict (via postgres)."""
        raw = self.psql(
            f"SELECT c.value FROM {tenant}.contexts c "
            f"JOIN {tenant}.workflow_executions we ON we.context_id = c.id "
            f"WHERE we.id = '{execution_id}';"
        )
        try:
            return json.loads(raw) if raw else {}
        except json.JSONDecodeError:
            return {}

    def server_restart_count(self):
        data = self.kubectl_json("get", "pods", "-n", self.ns, "-l",
                                 "app.kubernetes.io/name=cloacina-server")
        pods = (data or {}).get("items", [])
        assert pods, "no server pod found: the restart count would be a false zero"
        total = 0
        for pod in pods:
            for cs in pod.get("status", {}).get("containerStatuses", []):
                total += cs.get("restartCount", 0)
        return total

    # -- provisioning ------------------------------------------------------

    def prepare_compiler_image(self, skip_build, fresh=False):
        """Tag+push a compiler image to the local registry, building it from
        docker/Dockerfile.compiler when none is present. Returns the in-cluster ref.

        With `fresh` (and no `skip_build`) it is always built from this
        checkout: the standing bring-up tags it with the commit
        (CLOACINA-T-1293), so an image from elsewhere must not get that tag."""
        host_ref = f"{self._registry_host()}/cloacina-compiler:{self.tag}"
        k8s_ref = f"{self._registry_k8s()}/cloacina-compiler:{self.tag}"
        if fresh and not skip_build:
            subprocess.run(["docker", "build", "-t", host_ref, "-f",
                            str(self.root / "docker" / "Dockerfile.compiler"), str(self.root)],
                           check=True)
            subprocess.run(["docker", "push", host_ref], check=True)
            return k8s_ref
        present = subprocess.run(["docker", "image", "inspect", host_ref],
                                 capture_output=True).returncode == 0
        if not present:
            src = next((s for s in COMPILER_SRC_IMAGES
                        if subprocess.run(["docker", "image", "inspect", s],
                                          capture_output=True).returncode == 0), None)
            if src:
                subprocess.run(["docker", "tag", src, host_ref], check=True)
            elif skip_build:
                raise AssertionError(
                    "--skip-build but no compiler image present; drop --skip-build to build "
                    "docker/Dockerfile.compiler, or `docker build -t cloacina-compiler:latest "
                    "-f docker/Dockerfile.compiler .` first")
            else:
                subprocess.run(["docker", "build", "-t", host_ref, "-f",
                                str(self.root / "docker" / "Dockerfile.compiler"), str(self.root)],
                               check=True)
        subprocess.run(["docker", "push", host_ref], check=True)
        return k8s_ref

    def _registry_host(self):
        from harness.k3s import REGISTRY_HOST
        return REGISTRY_HOST

    def _registry_k8s(self):
        from harness.k3s import REGISTRY_K8S
        return REGISTRY_K8S

    def provision_tenants(self, compiler_ref, agent_ref=None):
        """Create both tenants, mint a write key each, deploy a per-tenant
        compiler, and wait for one agent of each tenant to register.

        With `agent_ref`, the driver applies the agent of each tenant itself
        (`deploy_agent`). With none, the server's Kubernetes actuator makes
        them (CLOACINA_INITIAL_AGENTS=1).

        With `self.chart_compilers`, the driver applies no compiler: the
        server's actuator starts one for a tenant when its build queue gets a
        package (CLOACINA-T-1034). The driver's compilers that an older run
        left are removed, so each tenant has one compiler (CLOACINA-T-1326).
        Without it, `deploy_compiler` applies `compiler_ref`, and a compiler
        that is there rolls to it."""
        if self.chart_compilers:
            self.remove_driver_compilers()
        for tenant in self.tenants:
            code, body = self.api("POST", "/v1/tenants", key=self.bootstrap_key,
                                  body={"name": tenant}, expect=None)
            # A tenant that exists answers 400 with the SQL error, not 409.
            if code not in (200, 201, 409) and "already exists" not in str(body):
                raise AssertionError(f"creating tenant {tenant} -> {code}: {str(body)[:300]}")
            self.api("POST", f"/v1/tenants/{tenant}/limits", key=self.bootstrap_key,
                     body={"max_agents": 4}, expect=(200, 201))
            _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                                  body={"name": f"{tenant}-publish", "role": "write"},
                                  expect=(200, 201))
            self.keys[tenant] = created["key"]
            # The secrets routes need the tenant's admin role.
            _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                                  body={"name": f"{tenant}-admin", "role": "admin"},
                                  expect=(200, 201))
            self.admin_keys[tenant] = created["key"]
            if not self.chart_compilers:
                self.deploy_compiler(tenant, compiler_ref)
            if agent_ref is not None:
                self.deploy_agent(tenant, agent_ref)
        self.wait_for_agents()

    def deploy_agent(self, tenant, agent_ref):
        """Apply what the server's Kubernetes actuator would make for a tenant:
        the namespace, the agent key Secret, the hardened agent Deployment and
        the NetworkPolicy (egress to DNS and to the server pods only).

        The manifests copy `crates/cloacina-server-fleet/src/actuator/kubernetes.rs`
        (`agent_deployment_manifest`, `network_policy_manifest`) and the key
        has the actuator's role (`agent`, tenant-scoped). The driver does this
        because the server does not start with `fleet.actuator=kubernetes`
        today (see features/publishing/README.md). Keep the copy in step with
        the actuator, or the probe scenario measures the wrong pod.
        """
        ns = self.tenant_namespace(tenant)
        existing = self.kubectl_json("get", "deploy", "cloacina-agent", "-n", ns)
        if existing:
            # A Deployment that is there keeps its key; only a new image
            # changes it, and its pods roll (CLOACINA-T-1293).
            self.update_images(ns, existing, {rollout.AGENT: agent_ref})
            self.add_tenant_env(ns, existing)
            return
        _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                              body={"name": f"agent:{tenant}:bdd-driver",
                                    "role": self.agent_key_role},
                              expect=(200, 201))
        managed = {"cloacina.managed": "true"}
        labels = {"app.kubernetes.io/name": "cloacina-agent", "cloacina.managed": "true",
                  "cloacina.tenant": tenant}
        server_url = f"http://{self.release}-cloacina-server.{self.ns}.svc.cluster.local:8080"
        items = [
            {"apiVersion": "v1", "kind": "Namespace",
             "metadata": {"name": ns, "labels": managed}},
            {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
             "metadata": {"name": "cloacina-agent-key", "namespace": ns, "labels": managed},
             "stringData": {AGENT_SECRET_KEY: created["key"]}},
            {"apiVersion": "apps/v1", "kind": "Deployment",
             "metadata": {"name": "cloacina-agent", "namespace": ns, "labels": labels},
             "spec": {
                 "replicas": 1,
                 "selector": {"matchLabels": {"app.kubernetes.io/name": "cloacina-agent"}},
                 "template": {
                     "metadata": {"labels": labels},
                     "spec": {
                         "securityContext": {
                             "runAsNonRoot": True, "runAsUser": 10001, "runAsGroup": 10001,
                             "fsGroup": 10001, "seccompProfile": {"type": "RuntimeDefault"}},
                         "containers": [{
                             "name": "cloacina-agent",
                             "image": agent_ref,
                             "securityContext": {
                                 "allowPrivilegeEscalation": False,
                                 "readOnlyRootFilesystem": True,
                                 "capabilities": {"drop": ["ALL"]}},
                             "env": [
                                 {"name": "CLOACINA_SERVER", "value": server_url},
                                 {"name": "CLOACINA_API_KEY", "valueFrom": {"secretKeyRef": {
                                     "name": "cloacina-agent-key", "key": AGENT_SECRET_KEY}}}],
                             "envFrom": [TENANT_ENV_FROM],
                             "resources": {
                                 "requests": {"cpu": "250m", "memory": "256Mi"},
                                 "limits": {"cpu": "1", "memory": "1Gi"}},
                             "volumeMounts": [
                                 {"name": "home", "mountPath": "/home/cloacina"},
                                 {"name": "tmp", "mountPath": "/tmp"}],
                         }],
                         "volumes": [
                             {"name": "home", "emptyDir": {"sizeLimit": "2Gi"}},
                             {"name": "tmp", "emptyDir": {"sizeLimit": "1Gi"}}],
                     }}}},
            {"apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
             "metadata": {"name": "cloacina-agent-fleet", "namespace": ns, "labels": managed},
             "spec": {
                 "podSelector": {},
                 "policyTypes": ["Ingress", "Egress"],
                 "ingress": [],
                 "egress": [
                     {"to": [{"namespaceSelector": {"matchLabels": {
                         "kubernetes.io/metadata.name": "kube-system"}}}],
                      "ports": [{"protocol": "UDP", "port": 53}, {"protocol": "TCP", "port": 53}]},
                     {"to": [{"namespaceSelector": {"matchLabels": {
                         "kubernetes.io/metadata.name": self.ns}},
                         "podSelector": {"matchLabels": {
                             "app.kubernetes.io/name": "cloacina-server",
                             "app.kubernetes.io/instance": self.release}}}],
                      "ports": [{"protocol": "TCP", "port": 8080}]},
                 ]}},
        ]
        # The key travels on stdin, never on a command line.
        proc = subprocess.run(["kubectl", "apply", "-f", "-"],
                              input=json.dumps({"apiVersion": "v1", "kind": "List", "items": items}),
                              env=self._kube_env(), text=True, capture_output=True, check=False)
        if proc.returncode != 0:
            raise AssertionError(f"failed to apply the agent of {tenant}: {proc.stderr}")

    def add_tenant_env(self, namespace, deployment):
        """Give an agent Deployment that the driver applied before
        CLOACINA-T-1393 the `envFrom` of the tenant's environment Secret, as
        the actuator does. Its pods roll. Returns True when it changed."""
        containers = (((deployment.get("spec") or {}).get("template") or {}).get("spec") or {}) \
            .get("containers") or [{}]
        if TENANT_ENV_FROM in (containers[0].get("envFrom") or []):
            return False
        patch = [{"op": "add", "path": "/spec/template/spec/containers/0/envFrom",
                  "value": [TENANT_ENV_FROM]}]
        self.kubectl("patch", f"deploy/{deployment['metadata']['name']}", "-n", namespace,
                     "--type=json", "-p", json.dumps(patch))
        return True

    def update_images(self, namespace, deployment, wanted):
        """`kubectl set image` on a Deployment whose containers run another
        image than `wanted` (image name -> ref). Returns the changes; none
        when it runs them already, and then nothing restarts."""
        changes = rollout.image_updates(deployment, wanted)
        if changes:
            name = deployment["metadata"]["name"]
            self.kubectl("set", "image", f"deploy/{name}", *changes, "-n", namespace)
        return changes

    def deploy_compiler(self, tenant, compiler_ref):
        """kubectl apply a compiler Deployment scoped to the tenant's schema.

        The chart's compiler serves the public schema only; a tenant-scoped
        compiler (`--tenant-schema`) claims and builds only that tenant's
        packages, mirroring the per-tenant agent fleet. --dev-workspace resolves
        the fixtures' version deps against the baked /workspace, since the
        cloacina crates are not on crates.io.
        """
        # A Kubernetes name allows no underscore; a schema name allows no hyphen.
        name = "cloacina-compiler-" + tenant.replace("_", "-")
        limit = (["--build-timeout-s", str(int(self.compiler_build_timeout_s))]
                 if self.compiler_build_timeout_s else [])
        if self.compiler_build_rlimit_mem:
            limit += ["--build-rlimit-mem", self.compiler_build_rlimit_mem]
        manifest = {
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": name, "namespace": self.ns},
            "spec": {
                "replicas": 1,
                "selector": {"matchLabels": {"app": name}},
                "template": {
                    # CLOACINA-T-1069: harness.k3s.E2E_CLIENT_LABEL, which the
                    # e2e values list in postgresql.networkPolicy.from.
                    "metadata": {"labels": {"app": name, "cloacina-e2e-client": "true"}},
                    "spec": {"containers": [{
                        "name": "compiler",
                        "image": compiler_ref,
                        "imagePullPolicy": "IfNotPresent",
                        "args": ["--bind", "0.0.0.0:9000",
                                 "--database-url", self.db_url_incluster,
                                 "--poll-interval-ms", "1000",
                                 "--tenant-schema", tenant,
                                 "--cargo-target-dir", "/workspace/target",
                                 # Release, like the agent image that
                                 # loads the result and like the dependencies
                                 # the image already built. Online: the
                                 # default --frozen --offline needs a vendor dir.
                                 "--cargo-flags-replace=build",
                                 "--cargo-flags-replace=--release",
                                 "--cargo-flags-replace=--lib", *limit],
                        "env": [{"name": "CLOACINA_COMPILER_DEV_WORKSPACE", "value": "/workspace"}],
                    }]},
                },
            },
        }
        proc = subprocess.run(["kubectl", "apply", "-n", self.ns, "-f", "-"],
                              input=json.dumps(manifest), env=self._kube_env(),
                              text=True, capture_output=True, check=False)
        if proc.returncode != 0:
            raise AssertionError(f"failed to apply compiler for {tenant}: {proc.stderr}")

    def remove_driver_compilers(self):
        """Delete the compiler Deployments that `deploy_compiler` applied in
        the server namespace. With the server's actuator they are left from an
        older run: a second compiler for a tenant, which claims builds with
        other settings and does not roll with the actuator's (CLOACINA-T-1326).
        Returns the names removed."""
        data = self.kubectl_json("get", "deploy", "-n", self.ns) or {}
        names = rollout.driver_compilers(data.get("items") or [], self.ns)
        for name in names:
            self.kubectl("delete", "deploy", name, "-n", self.ns, "--ignore-not-found")
            print(f"  removed {self.ns}/{name}: the server's actuator makes the compilers")
        return names

    def wait_for_agents(self, timeout_s=180):
        """Wait until each tenant has at least one registered agent."""
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            _, roster = self.api("GET", "/v1/agents", key=self.bootstrap_key, expect=(200,))
            items = roster.get("items", []) if isinstance(roster, dict) else []
            have = {t for t in self.tenants if any(a.get("tenant_id") == t for a in items)}
            if have == set(self.tenants):
                return
            time.sleep(5)
        raise AssertionError("not every tenant has a registered agent within the timeout")

    # -- waits used by the steps ------------------------------------------

    def schedules(self, tenant, workflow, *, key):
        """The schedules the server holds for a workflow of a tenant."""
        code, body = self.api("GET", f"/v1/tenants/{tenant}/triggers", key=key, expect=None)
        if code != 200 or not isinstance(body, dict):
            return []
        return [t for t in body.get("items", []) if t.get("workflow_name") == workflow]

    def wait_build_status(self, tenant, name, expected, *, key, version=None, timeout_s=900):
        """Poll the versions list until `version` of package `name` (or, with
        no version, the newest upload) reaches one of `expected` build states.
        Returns the row."""
        started = time.time()
        deadline = started + timeout_s
        said = started
        last = None
        while time.time() < deadline:
            rows = self.list_versions(tenant, name, key=key) or []
            if version is not None:
                rows = [r for r in rows if r.get("version") == version]
            # Newest upload first: a version uploaded again has an old row too.
            if rows:
                last = rows[0]
                if last.get("build_status") in expected:
                    return last
            # A long build says that it is alive (CLOACINA-T-1394).
            if time.time() - said >= BUILD_PROGRESS_S:
                said = time.time()
                print(f"    {tenant}: {name} {version or '(newest)'} is "
                      f"{(last or {}).get('build_status') or 'not listed'} after "
                      f"{int(said - started)} s (the wait ends at {int(timeout_s)} s)", flush=True)
            time.sleep(3)
        brief = {k: (last or {}).get(k) for k in ("version", "build_status", "active", "superseded")}
        raise AssertionError(
            f"{name} {version or '(newest)'} did not reach {sorted(expected)} within {timeout_s}s; "
            f"last: {brief}; build_error: {builds.error_text((last or {}).get('build_error'))}")

    def ensure_version(self, tenant, name, fixture, version, *, key, timeout_s=900):
        """Make `version` of package `name` the one in service: publish it when
        the tenant does not have a good build of it yet, else make that build
        active again. Returns the row. For `Given` steps, so a scenario does
        not depend on which scenarios ran before it.

        A version the tenant has already is taken as it is, so a second run
        does not fail on "Package already exists": a good build is used, a
        build still to come is waited for, and a build that was refused or
        failed is removed and the version published again."""
        rows = [r for r in (self.list_versions(tenant, name, key=key) or [])
                if r.get("version") == version]
        good = next((r for r in rows if r.get("build_status") == "success"), None)
        live = [r for r in rows if not r.get("superseded")]
        if good is None and any(r.get("build_status") in ("pending", "building") for r in live):
            row = self.wait_build_status(tenant, name, {"success", "failed"}, key=key,
                                         version=version, timeout_s=timeout_s)
            good = row if row.get("build_status") == "success" else None
        if good is None:
            if live:
                self.remove_version(tenant, name, version, key=key)
            archive = self.pack(self.stage_fixture(fixture, version=version))
            code, out, err = self.publish_archive(archive, tenant=tenant, key=key)
            # "already exists": another upload of the version came first.
            assert code == 0 or "already exists" in f"{err} {out}", (
                f"publishing {name} {version} failed: {err or out}")
            good = self.wait_build_status(tenant, name, {"success", "failed"}, key=key,
                                          version=version, timeout_s=timeout_s)
            assert good.get("build_status") == "success", (
                f"{name} {version} did not build in {tenant}: {builds.error_text(good.get('build_error'))}")
        deadline = time.time() + 60
        while time.time() < deadline:
            active = self.active_version(tenant, name, key=key)
            if active and active.get("version") == version:
                return active
            if good.get("superseded"):
                self.api("POST", f"/v1/tenants/{tenant}/workflows/{name}/versions/{version}/activate",
                         key=key, body={}, expect=None)
            time.sleep(2)
        raise AssertionError(f"{name} {version} is built but did not come into service")

    def remove_version(self, tenant, name, version, *, key):
        """Remove every row of one version of a package, in any build state
        but `building` (CLOACINA-T-1122). A version that is not there is not
        an error."""
        self.api("DELETE", f"/v1/tenants/{tenant}/workflows/{name}/{version}", key=key,
                 expect=(200, 404))

    def list_versions(self, tenant, name, *, key):
        """The CLOACINA-T-1018 versions list, or None when the route is absent."""
        code, body = self.api("GET", f"/v1/tenants/{tenant}/workflows/{name}/versions",
                              key=key, expect=None)
        if code == 200 and isinstance(body, dict):
            return body.get("items", [])
        return None

    def active_version(self, tenant, name, *, key):
        rows = self.list_versions(tenant, name, key=key)
        if rows is None:
            return None
        return next((r for r in rows if r.get("active")), None)
