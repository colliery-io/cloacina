"""One compiler for each tenant (CLOACINA-T-1326). With the server's actuator
the suite applies no compiler and removes the ones an older run left in the
server namespace; without it, the suite's compilers get the new image. Fake
kubectl and a fake server: nothing here reaches a cluster."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest
from unittest import mock

from suite import rollout

HERE = os.path.dirname(os.path.abspath(__file__))
BDD = os.path.dirname(os.path.dirname(HERE))

# The folder that holds the `bdd` package.
sys.path.insert(0, os.path.dirname(BDD))

from bdd import tenant_code_steps  # noqa: E402
from bdd.world import PublishWorld  # noqa: E402

NS = "cloacina-bdd-standing"
OLD = "sha256:" + "a" * 64
NEW = "sha256:" + "b" * 64
OLD_REF = "registry:5000/cloacina-compiler:bdd-standing"
NEW_REF = f"registry:5000/cloacina-compiler:5e84856790ff@{NEW}"


def driver_compiler(name, namespace=NS, image=OLD_REF):
    return {"metadata": {"name": name, "namespace": namespace},
            "spec": {"selector": {"matchLabels": {"app": name}},
                     "template": {"spec": {"containers": [{"name": "compiler", "image": image}]}}}}


def other(name, namespace=NS, labels=None):
    return {"metadata": {"name": name, "namespace": namespace},
            "spec": {"selector": {"matchLabels": labels or {"app.kubernetes.io/name": name}}}}


def pod(name, namespace, image, image_id):
    return {"metadata": {"name": name, "namespace": namespace,
                         "ownerReferences": [{"kind": "ReplicaSet", "name": f"{name}-rs"}]},
            "spec": {"containers": [{"name": "c", "image": image}]},
            "status": {"phase": "Running",
                       "containerStatuses": [{"name": "c", "imageID": image_id, "ready": True}]}}


class FakeWorld:
    """A PublishWorld with a fake server and a fake kubectl."""

    def __init__(self, deployments, chart_compilers, tenants=("team_a", "team_b")):
        world = PublishWorld.__new__(PublishWorld)
        world.ns = NS
        world.release = "bdd-standing"
        world.tenants = tenants
        world.chart_compilers = chart_compilers
        world.keys, world.admin_keys = {}, {}
        world.bootstrap_key = "bootstrap"
        world.db_url_incluster = "postgres://cloacina:cloacina@bdd-standing-postgresql:5432/cloacina"
        world.api = self.api
        world.kubectl = self.kubectl
        world.kubectl_json = self.kubectl_json
        world.deploy_agent = lambda tenant, ref: self.calls.append(("deploy_agent", tenant))
        world.wait_for_agents = lambda: None
        world._kube_env = lambda: {}
        self.world = world
        self.deployments = list(deployments)
        self.calls = []
        self.applied = []

    def api(self, method, path, *, key, body=None, expect=None, **_):
        return 201, {"key": f"key-for-{path}"}

    def kubectl(self, *args, check=True, capture=True):
        self.calls.append(("kubectl",) + args)
        if args[:2] == ("delete", "deploy"):
            self.deployments = [d for d in self.deployments if d["metadata"]["name"] != args[2]]
        return subprocess.CompletedProcess(args, 0, "", "")

    def kubectl_json(self, *args):
        if args[:2] == ("get", "deploy") and len(args) == 4:
            return {"items": [d for d in self.deployments if d["metadata"]["namespace"] == args[3]]}
        return None

    def fake_run(self, cmd, input=None, **_):
        self.applied.append((cmd, json.loads(input) if input else None))
        return subprocess.CompletedProcess(cmd, 0, "", "")

    def provision(self, compiler_ref):
        with mock.patch("bdd.world.subprocess.run", side_effect=self.fake_run):
            self.world.provision_tenants(compiler_ref, agent_ref=None)

    def deleted(self):
        return [c[3] for c in self.calls if c[:3] == ("kubectl", "delete", "deploy")]


class DriverCompilersTest(unittest.TestCase):
    def test_finds_the_suites_compilers_in_the_server_namespace_only(self):
        deployments = [
            driver_compiler("cloacina-compiler-team-a"),
            driver_compiler("cloacina-compiler-team-b"),
            # The actuator's, in a tenant namespace.
            other("cloacina-compiler", "cloacina-tenant-team-a",
                  {"app.kubernetes.io/name": "cloacina-compiler"}),
            # The chart's and other Deployments of the server namespace.
            other("bdd-standing-cloacina-server"),
            other("bdd-standing-cloacina-compiler"),
            other("cloacina-compiler-shaped", labels={"app.kubernetes.io/name": "x"}),
            driver_compiler("cloacina-compiler-team-c", namespace="elsewhere"),
        ]
        self.assertEqual(rollout.driver_compilers(deployments, NS),
                         ["cloacina-compiler-team-a", "cloacina-compiler-team-b"])

    def test_none(self):
        self.assertEqual(rollout.driver_compilers([], NS), [])


class ChartActuatorTest(unittest.TestCase):
    """--chart-actuator: no compiler of the suite's; the leftovers go."""

    def test_removes_the_leftovers_and_applies_no_compiler(self):
        fake = FakeWorld([driver_compiler("cloacina-compiler-team-a"),
                          driver_compiler("cloacina-compiler-team-b"),
                          other("bdd-standing-cloacina-server")], chart_compilers=True)
        fake.provision(NEW_REF)
        self.assertEqual(fake.deleted(), ["cloacina-compiler-team-a", "cloacina-compiler-team-b"])
        self.assertEqual(fake.applied, [], "the suite applied a compiler under --chart-actuator")
        self.assertEqual([d["metadata"]["name"] for d in fake.deployments],
                         ["bdd-standing-cloacina-server"])

    def test_nothing_to_remove(self):
        fake = FakeWorld([other("bdd-standing-cloacina-server")], chart_compilers=True)
        fake.provision(NEW_REF)
        self.assertEqual(fake.deleted(), [])
        self.assertEqual(fake.applied, [])

    def test_the_digest_check_passes_once_the_leftovers_are_gone(self):
        # The fourth standing run: the actuator's compilers rolled, the
        # suite's ran the old image, and the check stopped the bring-up.
        actuator = pod("cloacina-compiler-x", "cloacina-tenant-team-a",
                       NEW_REF, f"registry:5000/cloacina-compiler@{NEW}")
        leftover = pod("cloacina-compiler-team-a-y", NS, OLD_REF,
                       f"registry:5000/cloacina-compiler@{OLD}")
        expected = {rollout.COMPILER: NEW}
        problems, _ = rollout.judge([actuator, leftover], expected, NS)
        self.assertEqual(len(problems), 1)
        self.assertIn("cloacina-compiler-team-a-y", problems[0])
        problems, counts = rollout.judge([actuator], expected, NS)
        self.assertEqual((problems, counts), ([], {rollout.COMPILER: 1}))

    def test_tenant_code_reads_the_build_job_of_the_build(self):
        # CLOACINA-T-1416: a build is a Job `cloacina-build-<id>`; its pod has
        # the label `cloacina.build=<id>`.
        fake = FakeWorld([], chart_compilers=True)
        build = "0b7c9a52-2f4e-4d1a-9a77-6d0f2c1b8e10"
        pods = {"cloacina-tenant-team-a": [(f"cloacina-build-{build}-x7k2p", build),
                                           ("cloacina-build-maintenance-q1w-r4t", "maintenance"),
                                           ("cloacina-agent-7f-xyz", None)],
                NS: [("cloacina-compiler-team-a-6c-def", None)]}

        def kubectl_json(*args):
            wanted = args[args.index("-l") + 1].split("=", 1)[1] if "-l" in args else None
            return {"items": [{"metadata": {"name": name}} for name, label in pods.get(args[3], [])
                              if wanted is None or label == wanted]}

        fake.world.kubectl_json = kubectl_json
        found = tenant_code_steps._build_pods(fake.world, "team_a", build)
        self.assertEqual([(ns, name) for ns, name, _ in found],
                         [("cloacina-tenant-team-a", f"cloacina-build-{build}-x7k2p")])


class SuiteCompilersTest(unittest.TestCase):
    """No --chart-actuator: the suite's compilers get the new image."""

    def test_applies_the_new_image_for_each_tenant_and_removes_nothing(self):
        fake = FakeWorld([driver_compiler("cloacina-compiler-team-a"),
                          driver_compiler("cloacina-compiler-team-b")], chart_compilers=False)
        fake.provision(NEW_REF)
        self.assertEqual(fake.deleted(), [])
        manifests = [manifest for cmd, manifest in fake.applied if cmd[:2] == ["kubectl", "apply"]]
        self.assertEqual([m["metadata"]["name"] for m in manifests],
                         ["cloacina-compiler-team-a", "cloacina-compiler-team-b"])
        for manifest in manifests:
            self.assertEqual(manifest["metadata"]["namespace"], NS)
            containers = manifest["spec"]["template"]["spec"]["containers"]
            self.assertEqual([c["image"] for c in containers], [NEW_REF])
        # An existing Deployment on the old image changes, so its pods roll.
        self.assertEqual(rollout.image_updates(driver_compiler("cloacina-compiler-team-a"),
                                               {rollout.COMPILER: NEW_REF}),
                         [f"compiler={NEW_REF}"])

    def test_tenant_code_reads_the_suites_compiler(self):
        fake = FakeWorld([], chart_compilers=False)
        pods = {NS: ["cloacina-compiler-team-a-6c-def", "cloacina-compiler-team-b-6c-ghi",
                     "bdd-standing-cloacina-server-1"]}
        fake.world.kubectl_json = lambda *args: {"items": [
            {"metadata": {"name": name}} for name in pods.get(args[3], [])]}
        found = tenant_code_steps._build_pods(fake.world, "team_a", "any-build")
        self.assertEqual([(ns, name) for ns, name, _ in found],
                         [(NS, "cloacina-compiler-team-a-6c-def")])


if __name__ == "__main__":
    unittest.main()
