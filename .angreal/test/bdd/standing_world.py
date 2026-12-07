"""The world of the standing workload (CLOACINA-T-1107).

It is the world of the publishing chapter (`world.PublishWorld`) with the
workload's three tenants, and the few things only the standing workload
does: more than one agent for each tenant, the secret of the self-driving
workflow, the schedules, and the settings file of the checker.

Every method here can be called again on a deployment that is already up:
it makes what is missing and leaves the rest. The workload stands for days;
the driver comes back to it.

Nothing in this file runs against a cluster until a method is called.
"""

from __future__ import annotations

import base64
import json
import os
import subprocess
import time
from pathlib import Path

from .suite import (alerts, aws_emulator, mysql_pod, provider_services, receiver, redpanda,
                    workload)
from .world import PublishWorld

TERMINAL = ("Completed", "Failed", "Cancelled")


class StandingWorld(PublishWorld):
    compiler_build_timeout_s = workload.COMPILER_BUILD_TIMEOUT_S
    compiler_build_rlimit_mem = workload.COMPILER_BUILD_RLIMIT_MEM

    def __init__(self, *, settings_path, database_port, **kwargs):
        super().__init__(**kwargs)
        self.tenants = workload.TENANTS
        self.settings_path = Path(settings_path)
        self.database_port = database_port
        # Read keys for the checker, one for each tenant.
        self.checker_keys = {}
        # An `agent` key of each tenant that no agent uses: the checker's
        # calls on the agent routes of the other tenants (CLOACINA-T-1113).
        self.checker_agent_keys = {}
        # The agent image, for the pods a scenario starts (CLOACINA-T-1113).
        self.agent_image = None
        # True once the packages, the secret and the schedules are in place.
        self.workload_ready = False
        # The password of each tenant's role in the Postgres pod of the
        # provider tasks (CLOACINA-T-1394); `ensure_tenant_env` fills it.
        self.provider_passwords = {}

    # -- tenants and agents --------------------------------------------------

    def provision_workload_tenants(self, compiler_ref, agent_ref=None):
        """The tenants and their keys (as the publishing chapter makes them;
        without `--chart-actuator`, the suite's own compilers), then the workload's number of agents for each tenant and
        a read key for the checker."""
        self.provision_tenants(compiler_ref, agent_ref=agent_ref)
        for tenant in self.tenants:
            self.api("POST", f"/v1/tenants/{tenant}/limits", key=self.bootstrap_key,
                     body={"max_agents": workload.MAX_AGENTS_PER_TENANT}, expect=(200, 201))
            self.scale_agents(tenant, workload.AGENTS_PER_TENANT, applied_by_driver=agent_ref is not None)
            _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                                  body={"name": f"{tenant}-checker", "role": "read"},
                                  expect=(200, 201))
            self.checker_keys[tenant] = created["key"]
            _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                                  body={"name": f"{tenant}-checker-agent", "role": "agent"},
                                  expect=(200, 201))
            self.checker_agent_keys[tenant] = created["key"]
        self.wait_for_agent_count(workload.AGENTS_PER_TENANT)

    def scale_agents(self, tenant, count, *, applied_by_driver):
        """Bring a tenant to `count` agents."""
        if applied_by_driver:
            # The driver applied the agent Deployment itself: scale it.
            self.kubectl("scale", "deploy/cloacina-agent", "-n", self.tenant_namespace(tenant),
                         f"--replicas={count}")
            return
        # The server's actuator owns the agents: one more for each call.
        for _ in range(count + 1):
            _, fleet = self.api("GET", f"/v1/tenants/{tenant}/fleet", key=self.bootstrap_key,
                                expect=(200,))
            if int((fleet or {}).get("desired_count") or 0) >= count:
                return
            self.api("POST", f"/v1/tenants/{tenant}/fleet/provision", key=self.bootstrap_key,
                     expect=(200, 201))
        raise AssertionError(f"{tenant} did not reach a desired count of {count} agents")

    def ensure_pool(self, tenant, pool):
        """Make the agent pool `pool` of a tenant through the pool API, with a
        max of 0 agents, when the tenant does not have it. A package whose
        task names a pool the tenant does not have is refused at publish
        (CLOACINA-T-1027). A pool that exists keeps its settings. The pool
        stays after: the packages that name it stay valid, and with a max of
        0 the server's actuator starts no agent for it. Returns True when this
        call made the pool."""
        path = f"/v1/tenants/{tenant}/pools/{pool}"
        code, _ = self.api("GET", path, key=self.bootstrap_key, expect=(200, 404))
        if code == 200:
            return False
        self.api("PUT", path, key=self.bootstrap_key, body={"max_agents": 0}, expect=(200,))
        return True

    def agent_counts(self):
        """tenant -> registered agents, from the roster."""
        _, roster = self.api("GET", "/v1/agents", key=self.bootstrap_key, expect=(200,))
        items = roster.get("items", []) if isinstance(roster, dict) else []
        return {tenant: sum(1 for agent in items if agent.get("tenant_id") == tenant)
                for tenant in self.tenants}

    def wait_for_agent_count(self, count, timeout_s=300):
        deadline = time.time() + timeout_s
        counts = {}
        while time.time() < deadline:
            counts = self.agent_counts()
            if all(have >= count for have in counts.values()):
                return counts
            time.sleep(5)
        raise AssertionError(f"not every tenant has {count} registered agents: {counts}")

    # -- the workload ----------------------------------------------------------

    def publish_workload(self, tenant):
        """Publish each package of the workload to a tenant with the tenant's
        own write key, unless the tenant already has a good build of it.

        One package at a time, and the callers go one tenant at a time: each
        build ends before the next one starts, so one build Job runs at a
        time (CLOACINA-T-1394; the cluster cap of the standing values is 1
        too, CLOACINA-T-1414). A version with a good build is not
        published again. A version whose build failed is removed and
        published again. The first build that fails stops the bring-up."""
        rows = {}
        place = f"{self.tenants.index(tenant) + 1} of {len(self.tenants)}"
        print(f"  {tenant} (tenant {place}): {len(workload.PACKAGES)} packages, one build at a time",
              flush=True)
        for package in workload.PACKAGES:
            started = time.time()
            rows[package.name] = self.ensure_version(
                tenant, package.name, package.fixture, package.version, key=self.keys[tenant],
                timeout_s=package.build_timeout_s)
            print(f"    {tenant}: {package.name} {package.version} in service "
                  f"after {int(time.time() - started)} s", flush=True)
        return rows

    def ensure_driver_secret(self, tenant):
        """A write key of the tenant, kept as the tenant secret that its
        self-driving workflow reads. A new key each call: the old secret
        value is replaced, never read back."""
        _, created = self.api("POST", f"/v1/tenants/{tenant}/keys", key=self.bootstrap_key,
                              body={"name": f"{tenant}-self-driving", "role": "write"},
                              expect=(200, 201))
        fields = {"key": created["key"]}
        code, body = self.api("POST", f"/v1/tenants/{tenant}/secrets", key=self.bootstrap_key,
                              body={"name": workload.DRIVER_SECRET, "fields": fields}, expect=None)
        if code not in (200, 201):
            code, body = self.api("PUT", f"/v1/tenants/{tenant}/secrets/{workload.DRIVER_SECRET}",
                                  key=self.bootstrap_key, body={"fields": fields}, expect=None)
        if code not in (200, 201, 204):
            raise AssertionError(f"storing the self-driving secret of {tenant} -> {code}: "
                                 f"{str(body)[:200]}")

    def ensure_probe_secret(self, tenant):
        """The secret the probe of the chapter "tenants" declares. Its value
        names the tenant, so another tenant's probe can look for it; it opens
        nothing."""
        fields = {"token": f"{tenant}-probe-only"}
        code, body = self.api("POST", f"/v1/tenants/{tenant}/secrets", key=self.bootstrap_key,
                              body={"name": workload.PROBE_SECRET, "fields": fields}, expect=None)
        if code not in (200, 201):
            code, body = self.api("PUT", f"/v1/tenants/{tenant}/secrets/{workload.PROBE_SECRET}",
                                  key=self.bootstrap_key, body={"fields": fields}, expect=None)
        if code not in (200, 201, 204):
            raise AssertionError(f"storing the probe secret of {tenant} -> {code}: {str(body)[:200]}")

    def instance_params(self, tenant, schedule):
        if not schedule.bind_driver_secret:
            return {}
        others = [name for name in self.tenants if name != tenant]
        position = self.tenants.index(tenant)
        return {
            "tenant": tenant,
            "offset": workload.TENANT_OFFSETS[tenant],
            "other_tenant": self.tenants[(position + 1) % len(self.tenants)] if others else "",
            # A reference, not a value: the instance names the secret.
            workload.DRIVER_SECRET: {"$secret": workload.DRIVER_SECRET},
        }

    def setup_schedules(self, tenant):
        """Create the workflow instances of the workload that the tenant does
        not have yet. The other schedules come with their packages."""
        made = []
        for schedule in workload.SCHEDULES:
            if schedule.kind != "instance":
                continue
            path = f"/v1/tenants/{tenant}/workflows/{schedule.workflow}/instances"
            code, _ = self.api("GET", f"{path}/{schedule.instance}", key=self.keys[tenant], expect=None)
            if code == 200:
                continue
            body = {"instance_name": schedule.instance, "cron": schedule.cron,
                    "params": self.instance_params(tenant, schedule)}
            if schedule.catchup:
                body["catchup_policy"] = schedule.catchup
            if schedule.max_active_runs:
                body["max_active_runs"] = schedule.max_active_runs
            code, answer = self.api("POST", path, key=self.keys[tenant], body=body, expect=None)
            if code not in (200, 201, 409):
                raise AssertionError(f"creating the instance {schedule.instance} of "
                                     f"{schedule.workflow} in {tenant} -> {code}: {str(answer)[:300]}")
            made.append(f"{schedule.workflow}/{schedule.instance}")
        return made

    def ensure_workload(self):
        """Packages, secret and schedules for every tenant, once."""
        if self.workload_ready:
            return
        for tenant in self.tenants:
            self.publish_workload(tenant)
            self.ensure_driver_secret(tenant)
            self.ensure_probe_secret(tenant)
            self.setup_schedules(tenant)
        self.workload_ready = True

    def stage_fixture(self, name, *, version=None, patch_crates=False):
        """A fixture staged as the publishing chapter stages it, with
        `__WORKSPACE__` in its manifests made the workspace the compiler image
        carries: the reactor's package names its provider by path."""
        staged = super().stage_fixture(name, version=version, patch_crates=patch_crates)
        for rel in ("package.toml", "Cargo.toml"):
            path = staged / rel
            if path.exists():
                text = path.read_text()
                if "__WORKSPACE__" in text:
                    path.write_text(text.replace("__WORKSPACE__", "/workspace"))
        return staged

    # -- the reactor's broker (CLOACINA-T-1393) ------------------------------------

    def _apply(self, items, what):
        proc = subprocess.run(["kubectl", "apply", "-f", "-"],
                              input=json.dumps({"apiVersion": "v1", "kind": "List", "items": items}),
                              env=self._kube_env(), text=True, capture_output=True, check=False)
        if proc.returncode != 0:
            raise AssertionError(f"failed to apply {what}: {proc.stderr}")

    def deploy_redpanda(self):
        """The Redpanda broker in the deployment's namespace, ready, and a
        topic for each tenant. A broker that is there stays as it is."""
        self._apply(redpanda.manifests(self.ns), "the Redpanda broker")
        self.kubectl("rollout", "status", f"deploy/{workload.REDPANDA}", "-n", self.ns,
                     "--timeout=300s")
        for tenant in self.tenants:
            proc = self.kubectl(*redpanda.create_topic_args(self.ns, tenant), check=False)
            output = f"{proc.stdout}\n{proc.stderr}"
            if not redpanda.topic_made(proc.returncode, output):
                raise AssertionError(f"the topic of {tenant} was not made: {output.strip()[-400:]}")
            print(f"  topic {workload.reactor_topic(tenant)}: there")

    def _kubectl_stdin(self, args, text):
        """One `kubectl` call that reads `text` on its standard input."""
        return subprocess.run(["kubectl", *args], input=text, env=self._kube_env(), text=True,
                              capture_output=True, check=False)

    def _secret_data(self, name, namespace):
        """The decoded values of a Secret, or {} when it is not there."""
        existing = self.kubectl_json("get", "secret", name, "-n", namespace)
        return {key: base64.b64decode(value).decode("utf-8", "replace")
                for key, value in ((existing or {}).get("data") or {}).items()}

    def ensure_tenant_env(self):
        """In each tenant's namespace: the Secret the agents get their
        environment from, and the NetworkPolicies that let them reach the
        broker of the reactor (CLOACINA-T-1393) and the services of the
        provider tasks (CLOACINA-T-1394). The Secret holds the broker, the
        topic and the group of the reactor, and the addresses and the test
        credentials of the provider tasks and of the MySQL tasks
        (CLOACINA-T-1395). A credential that is there is
        kept; one that is absent is made. Returns the tenants whose Secret
        was made or changed: their running agents do not have it yet."""
        changed = []
        for tenant in self.tenants:
            namespace = workload.agent_namespace(tenant)
            have = self._secret_data(workload.TENANT_ENV_SECRET, namespace)
            credentials = provider_services.new_credentials(have)
            self.provider_passwords[tenant] = credentials["POSTGRES_STANDING_PASSWORD"]
            more = provider_services.tenant_env(tenant, self.ns, credentials)
            more.update(mysql_pod.tenant_env(tenant, self.ns, mysql_pod.credentials(have)))
            secret = redpanda.tenant_env_secret(tenant, self.ns, more)
            self._apply([redpanda.tenant_namespace_manifest(tenant), secret,
                         redpanda.agent_egress_policy(tenant, self.ns),
                         provider_services.agent_egress_policy(tenant, self.ns)],
                        f"the agents' environment of {tenant}")
            if have != secret["stringData"]:
                changed.append(tenant)
        return changed

    def deploy_provider_services(self, image):
        """The services of the provider tasks (CLOACINA-T-1394) in the
        deployment's namespace: the receiver (`suite/receiver.py`), on
        `image` (the agent image: it has Python), and the suite's own
        Postgres pod with a role, a database and a table for each tenant.
        Call it after `ensure_tenant_env`, which makes the passwords."""
        script = (Path(__file__).resolve().parent / "suite" / "receiver.py").read_text()
        self._apply(receiver.manifests(self.ns, image, script, python=workload.AGENT_PYTHON),
                    "the provider receiver")
        admin = self._secret_data(provider_services.PG_INIT_SECRET, self.ns)
        admin_password = provider_services.credential(admin.get("POSTGRES_PASSWORD"))
        sql = provider_services.setup_sql(self.provider_passwords)
        self._apply(provider_services.postgres_manifests(self.ns, admin_password, sql),
                    "the Postgres pod of the provider tasks")
        for name in (receiver.NAME, provider_services.PG):
            self.kubectl("rollout", "status", f"deploy/{name}", "-n", self.ns, "--timeout=300s")
        # A pod that was there already ran the script of an older bring-up:
        # run this one in it too. It goes in on stdin: it holds the passwords.
        proc = self._kubectl_stdin(provider_services.setup_args(self.ns), sql)
        if proc.returncode != 0:
            raise AssertionError("the databases of the provider tasks were not made: "
                                 f"{proc.stderr.strip()[-400:]}")
        print(f"  a role and a database for each of {', '.join(sorted(self.provider_passwords))}")

    def deploy_mysql(self):
        """The MySQL pod of the MySQL tasks (CLOACINA-T-1395) in the
        deployment's namespace, with a user, a database, a table and a
        procedure for each tenant, and in each tenant's namespace the
        NetworkPolicy that lets its agents reach the pod. Call it after
        `ensure_tenant_env`, which makes the passwords: this reads them from
        the Secret of each tenant."""
        passwords = {}
        for tenant in self.tenants:
            env = self._secret_data(workload.TENANT_ENV_SECRET, workload.agent_namespace(tenant))
            passwords[tenant] = env.get(mysql_pod.PASSWORD_VAR)
        root = self._secret_data(mysql_pod.INIT_SECRET, self.ns)
        root_password = provider_services.credential(root.get(mysql_pod.ROOT_PASSWORD))
        sql = mysql_pod.setup_sql(passwords)
        self._apply(mysql_pod.manifests(self.ns, root_password, sql)
                    + [mysql_pod.agent_egress_policy(tenant, self.ns) for tenant in self.tenants],
                    "the MySQL pod")
        self.kubectl("rollout", "status", f"deploy/{mysql_pod.NAME}", "-n", self.ns,
                     "--timeout=600s")
        # A pod that was there already ran the script of an older bring-up:
        # run this one in it too. It goes in on stdin: it holds the passwords.
        proc = self._kubectl_stdin(mysql_pod.setup_args(self.ns), sql)
        if proc.returncode != 0:
            raise AssertionError("the databases of the MySQL tasks were not made: "
                                 f"{proc.stderr.strip()[-400:]}")
        print(f"  a user and a database for each of {', '.join(sorted(passwords))}")

    def prepare_aws_emulator_image(self, skip_build):
        """The image of the AWS Emulator (CLOACINA-T-1396) in the local
        registry, built from `providers/aws-emulator/Dockerfile` when Docker
        does not have it. Its tag comes from the Dockerfile, not from the
        commit: the same Dockerfile is built one time, and the emulator's pod
        does not start again at each bring-up. Returns the in-cluster ref."""
        folder = self.root / "providers" / "aws-emulator"
        tag = aws_emulator.image_tag((folder / "Dockerfile").read_text())
        host_ref = f"{self._registry_host()}/{aws_emulator.IMAGE_NAME}:{tag}"
        present = subprocess.run(["docker", "image", "inspect", host_ref],
                                 capture_output=True).returncode == 0
        if not present:
            if skip_build:
                raise AssertionError(f"--skip-build but no image {host_ref}; drop --skip-build "
                                     "to build providers/aws-emulator/Dockerfile")
            subprocess.run(["docker", "build", "-t", host_ref, str(folder)], check=True)
        subprocess.run(["docker", "push", host_ref], check=True)
        return f"{self._registry_k8s()}/{aws_emulator.IMAGE_NAME}:{tag}"

    def deploy_aws_emulator(self, emulator_image, relay_image):
        """The AWS Emulator of the AWS provider tasks (CLOACINA-T-1396) in
        the deployment's namespace, with its relay (`suite/aws_emulator.py`)
        on `relay_image` (the agent image: it has Python). The pod is ready
        when the emulator has the bucket of each tenant."""
        script = (Path(__file__).resolve().parent / "suite" / "aws_emulator.py").read_text()
        self._apply(aws_emulator.manifests(self.ns, emulator_image, relay_image, script,
                                           self.tenants, python=workload.AGENT_PYTHON),
                    "the AWS Emulator")
        self.kubectl("rollout", "status", f"deploy/{aws_emulator.NAME}", "-n", self.ns,
                     "--timeout=300s")
        print("  a bucket for each of "
              + ", ".join(aws_emulator.bucket(tenant) for tenant in sorted(self.tenants)))

    def restart_agents(self, tenants):
        """Restart the agent Deployment of each tenant that has one, so its
        pods start with the tenant's environment. Returns the tenants
        restarted."""
        restarted = []
        for tenant in tenants:
            namespace = workload.agent_namespace(tenant)
            if self.kubectl_json("get", "deploy", "cloacina-agent", "-n", namespace) is None:
                continue
            self.kubectl("rollout", "restart", "deploy/cloacina-agent", "-n", namespace)
            self.kubectl("rollout", "status", "deploy/cloacina-agent", "-n", namespace,
                         "--timeout=300s")
            restarted.append(tenant)
        return restarted

    def deploy_alert_receiver(self, image):
        """The suite's alert receiver (`suite/alerts.py`, CLOACINA-T-1115) in
        the deployment's namespace, on `image` (the agent image: it has
        Python). The server's alert webhook points at its Service."""
        script = (Path(__file__).resolve().parent / "suite" / "alerts.py").read_text()
        items = alerts.manifests(self.ns, image, script)
        proc = subprocess.run(["kubectl", "apply", "-f", "-"],
                              input=json.dumps({"apiVersion": "v1", "kind": "List", "items": items}),
                              env=self._kube_env(), text=True, capture_output=True, check=False)
        if proc.returncode != 0:
            raise AssertionError(f"failed to apply the alert receiver: {proc.stderr}")
        self.kubectl("rollout", "status", f"deploy/{alerts.NAME}", "-n", self.ns, "--timeout=180s")

    # -- reading ---------------------------------------------------------------

    def cron_schedules(self, tenant):
        """workflow -> the cron schedules the server lists for it."""
        code, body = self.api("GET", f"/v1/tenants/{tenant}/triggers", key=self.keys[tenant],
                              expect=None)
        listed = {}
        if code == 200 and isinstance(body, dict):
            for item in body.get("items", []):
                if item.get("schedule_type") == "cron":
                    listed.setdefault(item.get("workflow_name"), []).append(item)
        return listed

    def runs(self, tenant, workflow, limit=50):
        """The newest runs of a workflow of a tenant."""
        code, body = self.api("GET", f"/v1/tenants/{tenant}/executions?workflow={workflow}&limit={limit}",
                              key=self.keys[tenant], expect=None)
        if code == 200 and isinstance(body, dict):
            return body.get("items", [])
        return []

    def driver_actions(self, tenant, runs=5):
        """What the self-driving workflow of a tenant recorded in its newest
        finished runs (read from the run's context in postgres)."""
        actions = []
        done = [run for run in self.runs(tenant, workload.DRIVER_WORKFLOW) if run.get("status") == "Completed"]
        for run in done[:runs]:
            context = self.execution_context(tenant, run["id"])
            actions.extend(context.get(workload.DRIVER_ACTIONS_KEY) or [])
        return actions

    # -- the checker's settings -------------------------------------------------

    @staticmethod
    def _write_owner_only(path, value):
        path = Path(path)
        path.parent.mkdir(parents=True, exist_ok=True)
        handle = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(handle, "w", encoding="utf-8") as out:
            json.dump(value, out, indent=1)
        os.chmod(str(path), 0o600)

    def write_checker_settings(self):
        """Write what the checker needs: the server URL, the database URL, a
        read key for each tenant, and for the tenant wall (CLOACINA-T-1113)
        each tenant's admin key and the agent key no agent uses. Owner-only:
        the file holds keys.

        The database credentials are the throwaway ones of the chart's test
        values, on a port that is forwarded to localhost."""
        settings = {
            "server": self.base_url,
            "database_url": f"postgres://cloacina:cloacina@127.0.0.1:{self.database_port}/cloacina",
            "keys": dict(self.checker_keys),
            "admin_keys": dict(self.admin_keys),
            "agent_keys": dict(self.checker_agent_keys),
        }
        self._write_owner_only(self.settings_path, settings)
        return settings

    def write_disturb_settings(self, path):
        """Write what the disturbance schedule needs (CLOACINA-T-1109): the
        server URL, a write key for each tenant (to start held runs) and a
        read key (to read the roster). Owner-only: the file holds keys."""
        settings = {
            "server": self.base_url,
            "keys": dict(self.keys),
            "read_keys": dict(self.checker_keys),
        }
        self._write_owner_only(path, settings)
        return settings
