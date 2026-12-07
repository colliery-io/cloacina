"""The standing deployment on build Jobs (COLLIERY-I-0705, CLOACINA-T-1414):
its values of `fleet.compiler`, the wait of the bring-up for the compilers of
an older server, the source that reads the Jobs, and the three rules of the
Publish row that judge them. Recorded snapshots and fake kubectl: nothing
here reaches a cluster."""

from __future__ import annotations

import copy
import json
import os
import re
import subprocess
import unittest
from unittest import mock

from suite import builds, engine, rules, sources, workload

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
CHART_VALUES = os.path.join(HERE, "..", "..", "..", "..", "..", "charts", "cloacina-server",
                            "values.yaml")

# The end of the publishing chapter's values with `--chart-actuator`.
PUBLISH_BASE = (
    "fleet:\n"
    "  actuator: kubernetes\n"
    "  compiler:\n"
    "    enabled: true\n"
    "    image:\n"
    "      repository: registry:5000/cloacina-compiler\n"
    "      tag: abc@sha256:1\n"
    "    cargoFlags: [build, --release, --lib]\n"
    "    devWorkspace: /workspace\n"
    "    targetDir: /workspace/target\n"
    "    hardened: false\n"
    "    egress: all\n"
    "extraEnv:\n"
)


def healthy():
    return sources.read_snapshot(HEALTHY)


def judge(data, rule_id):
    registry = rules.load()
    rule = next(rule for rule in registry.rules if rule.id == rule_id)
    return rule.judge(engine.Snapshot(data))


def rows(data, tenant):
    return data["tenants"][tenant]["db"]["build_rows"]["rows"]


def job(name, namespace="cloacina-tenant-team-a", ended=None):
    item = {"metadata": {"namespace": namespace, "name": name}, "status": {}}
    if ended:
        item["status"]["conditions"] = [{"type": ended, "status": "True"}]
    return item


def pod(name, namespace="cloacina-tenant-team-a", owner="Job", phase="Running", going=False):
    meta = {"namespace": namespace, "name": name, "ownerReferences": [{"kind": owner}]}
    if going:
        meta["deletionTimestamp"] = "2026-11-27T12:19:00Z"
    return {"metadata": meta, "status": {"phase": phase}}


def deployment(name="cloacina-compiler", namespace="cloacina-tenant-team-a"):
    return {"metadata": {"namespace": namespace, "name": name}}


class ValuesTest(unittest.TestCase):
    def test_the_standing_lines_follow_the_compiler_block(self):
        values = builds.with_compiler_values(PUBLISH_BASE)
        self.assertIn("    egress: all\n"
                      "    buildTimeoutSeconds: 3600\n"
                      "    buildRlimitMem: 8G\n"
                      "    maxBuilds: 1\n"
                      "extraEnv:\n", values)
        # No memory, no cache: the chart's defaults for a build Job.
        self.assertNotIn("resources", values)
        self.assertNotIn("cache", values)

    def test_values_with_no_compiler_block_stop_the_bring_up(self):
        with self.assertRaises(AssertionError):
            builds.with_compiler_values("fleet:\n  actuator: none\n")

    def test_values_with_a_setting_of_the_long_running_compiler_stop_the_bring_up(self):
        for old in ("    cooldownSeconds: 86400\n", "    pollIntervalMs: 1000\n",
                    "    cacheClaim:\n      enabled: true\n"):
            with self.assertRaises(AssertionError) as raised:
                builds.with_compiler_values(PUBLISH_BASE.replace("    egress: all\n",
                                                                 "    egress: all\n" + old))
            self.assertIn(old.split(":")[0].strip(), str(raised.exception))

    def test_each_standing_value_is_a_value_of_the_chart(self):
        # The keys directly under fleet.compiler in the chart's values.
        lines = open(CHART_VALUES, encoding="utf-8").read().splitlines()
        start = lines.index("fleet:")
        start = lines.index("  compiler:", start) + 1
        keys = set()
        for line in lines[start:]:
            if line.strip() and not line.startswith("   ") and not line.lstrip().startswith("#"):
                break
            match = re.match(r"^    ([A-Za-z]+):", line)
            if match:
                keys.add(match.group(1))
        self.assertIn("maxBuilds", keys)
        for line in builds.compiler_values().splitlines():
            self.assertIn(line.split(":")[0].strip(), keys, line)
        for old in builds.REMOVED_VALUES:
            self.assertNotIn(old, keys)

    def test_the_cap_and_the_log_line_agree(self):
        self.assertEqual(workload.COMPILER_MAX_BUILDS, 1)
        self.assertEqual(workload.BUILD_WAITS_CLUSTER, "build waits: cluster cap 1")


class KubeTest(unittest.TestCase):
    def test_an_old_compiler_is_the_deployment_in_a_tenant_namespace(self):
        found = builds.old_compilers([
            deployment(),
            deployment(namespace="cloacina-tenant-public"),
            # The chart's own compiler and the suite's, in the server namespace.
            deployment(namespace="cloacina-bdd-standing"),
            deployment("cloacina-compiler-team-a", "cloacina-bdd-standing"),
            deployment("cloacina-agent"),
        ])
        self.assertEqual(found, ["cloacina-tenant-public/cloacina-compiler",
                                 "cloacina-tenant-team-a/cloacina-compiler"])

    def test_a_compiler_pod_outside_a_job_is_idle(self):
        found = builds.idle_compiler_pods([
            pod("cloacina-build-1-abc"),
            pod("cloacina-compiler-5d9-abc", owner="ReplicaSet"),
            pod("cloacina-compiler-5d9-def", owner="ReplicaSet", going=True),
            pod("cloacina-compiler-5d9-ghi", owner="ReplicaSet", phase="Succeeded"),
            pod("cloacina-compiler-team-a-1", "cloacina-bdd-standing", owner="ReplicaSet"),
        ])
        self.assertEqual(found, ["cloacina-tenant-team-a/cloacina-compiler-5d9-abc"])

    def test_a_job_is_live_until_it_has_ended(self):
        found = builds.live_build_jobs([
            job("cloacina-build-1"),
            job("cloacina-build-maintenance-2", "cloacina-tenant-team-b"),
            job("cloacina-build-3", ended="Complete"),
            job("cloacina-build-4", ended="Failed"),
            job("other-job"),
            job("cloacina-build-5", "cloacina-bdd-standing"),
        ])
        self.assertEqual(found, ["cloacina-tenant-team-a/cloacina-build-1",
                                 "cloacina-tenant-team-b/cloacina-build-maintenance-2"])


class FakeClock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class WaitTest(unittest.TestCase):
    def test_the_wait_ends_when_the_server_has_deleted_the_old_compilers(self):
        clock = FakeClock()
        readings = [[deployment()], [deployment()], []]
        pods = [[pod("cloacina-compiler-5d9-abc", owner="ReplicaSet")],
                [pod("cloacina-compiler-5d9-abc", owner="ReplicaSet", going=True)], []]
        problems = builds.wait_for_no_old_compilers(lambda: readings.pop(0), lambda: pods.pop(0),
                                                    clock=clock, sleep=clock.sleep)
        self.assertEqual(problems, [])
        self.assertEqual(clock.now, 20)

    def test_a_compiler_that_stays_is_named_at_the_end(self):
        clock = FakeClock()
        problems = builds.wait_for_no_old_compilers(
            lambda: [deployment()], lambda: [], timeout_s=60, clock=clock, sleep=clock.sleep)
        self.assertEqual(problems, ["cloacina-tenant-team-a/cloacina-compiler: a compiler "
                                    "Deployment of an older server"])
        self.assertGreaterEqual(clock.now, 60)

    def test_a_reading_that_fails_is_a_problem(self):
        clock = FakeClock()
        problems = builds.wait_for_no_old_compilers(lambda: None, lambda: [], timeout_s=0,
                                                    clock=clock, sleep=clock.sleep)
        self.assertEqual(problems, ["the Deployments or the pods could not be read"])


class SourceTest(unittest.TestCase):
    def test_the_source_reads_the_tenant_namespaces_and_keeps_little(self):
        calls = []
        answers = {
            "deployments": [deployment(), deployment(namespace="cloacina-bdd-standing")],
            "pods": [dict(pod("cloacina-build-1-abc"), spec={"containers": [{"image": "x"}]})],
            "jobs": [dict(job("cloacina-build-1", ended="Complete"), spec={"template": {}})],
        }

        def run(cmd, **_):
            calls.append(cmd)
            return subprocess.CompletedProcess(cmd, 0, json.dumps({"items": answers[cmd[2]]}), "")

        with mock.patch("suite.sources.subprocess.run", side_effect=run):
            entry = sources.Builds("/tmp/kubeconfig").read()
        self.assertEqual([cmd[2] for cmd in calls], ["deployments", "pods", "jobs"])
        self.assertIn("metadata.name=cloacina-compiler", calls[0])
        self.assertIn(builds.COMPILER_SELECTOR, calls[1])
        self.assertIn(builds.JOB_LABEL, calls[2])
        self.assertEqual(entry["deployments"],
                         [{"metadata": {"namespace": "cloacina-tenant-team-a",
                                        "name": "cloacina-compiler"}}])
        self.assertNotIn("spec", entry["pods"][0])
        self.assertEqual(entry["jobs"][0]["status"]["conditions"],
                         [{"type": "Complete", "status": "True"}])

    def test_a_kubectl_that_fails_is_an_error_entry(self):
        def run(cmd, **_):
            return subprocess.CompletedProcess(cmd, 1, "", "connection refused")

        with mock.patch("suite.sources.subprocess.run", side_effect=run):
            entry = sources.Builds("/tmp/kubeconfig").read()
        self.assertIn("connection refused", entry["error"])


class BuildsAsJobsTest(unittest.TestCase):
    def test_holds_on_the_healthy_snapshot(self):
        verdict = judge(healthy(), "publishing.builds_as_jobs")
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)
        self.assertIn("1 build Jobs live", verdict.evidence)

    def test_a_compiler_deployment_that_stays_is_broken(self):
        data = healthy()
        data["builds"]["deployments"].append(deployment())
        verdict = judge(data, "publishing.builds_as_jobs")
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("cloacina-tenant-team-a/cloacina-compiler", verdict.details[0])

    def test_a_compiler_pod_between_builds_is_broken(self):
        data = healthy()
        data["builds"]["pods"].append(pod("cloacina-compiler-5d9-abc", owner="ReplicaSet"))
        self.assertEqual(judge(data, "publishing.builds_as_jobs").state, engine.BROKEN)

    def test_the_cluster_not_read_is_cannot_judge(self):
        data = healthy()
        data["builds"] = {"error": "kubectl get deployments: connection refused"}
        verdict = judge(data, "publishing.builds_as_jobs")
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("connection refused", verdict.evidence)


class WaitsAtCapTest(unittest.TestCase):
    def test_holds_on_the_healthy_snapshot(self):
        verdict = judge(healthy(), "publishing.build_waits_at_cap")
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)
        # team_b's row waited at 12:18 (text log), team_c's at 12:19 (coloured).
        self.assertIn("2 waits on the cluster cap 1 (tenants: team_b, team_c)", verdict.evidence)

    def test_more_live_jobs_than_the_cap_is_broken(self):
        data = healthy()
        data["builds"]["jobs"].append(job("cloacina-build-9", "cloacina-tenant-team-c"))
        verdict = judge(data, "publishing.build_waits_at_cap")
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("2 build Jobs live, over the cluster cap 1", verdict.details[0])

    def test_an_ended_job_does_not_count(self):
        data = healthy()
        data["builds"]["jobs"].append(job("cloacina-build-9", "cloacina-tenant-team-c",
                                          ended="Complete"))
        self.assertEqual(judge(data, "publishing.build_waits_at_cap").state, engine.HOLDS)

    def test_a_row_that_waited_and_failed_by_its_job_is_broken(self):
        data = healthy()
        row = rows(data, "team_c")[1]
        row["build_status"] = "failed"
        row["build_error"] = "the build Job failed: DeadlineExceeded"
        verdict = judge(data, "publishing.build_waits_at_cap")
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_c: standing-target-rust 0.1.3 waited on the cluster cap",
                      verdict.details[0])

    def test_a_row_that_waited_and_failed_to_compile_is_no_fault(self):
        # The self-driving workflow publishes a build error on purpose.
        data = healthy()
        row = rows(data, "team_c")[1]
        row["build_status"] = "failed"
        row["build_error"] = "error[E0425]: cannot find value `planned_build_error`"
        self.assertEqual(judge(data, "publishing.build_waits_at_cap").state, engine.HOLDS)

    def test_a_row_that_waits_too_long_is_broken(self):
        data = healthy()
        rows(data, "team_c")[1]["created_at"] = "2026-11-27T08:00:00.000"
        verdict = judge(data, "publishing.build_waits_at_cap")
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("has waited 15600 s for its build", verdict.details[0])

    def test_a_superseded_row_that_waits_is_no_fault(self):
        data = healthy()
        row = rows(data, "team_c")[1]
        row["created_at"] = "2026-11-27T08:00:00.000"
        row["superseded"] = True
        self.assertEqual(judge(data, "publishing.build_waits_at_cap").state, engine.HOLDS)

    def test_no_wait_yet_is_cannot_judge(self):
        data = healthy()
        data["admin"]["logs"]["build_waits"]["rows"] = []
        verdict = judge(data, "publishing.build_waits_at_cap")
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("no build waited on the cluster cap 1", verdict.evidence)

    def test_the_tenant_of_a_log_line_in_each_form(self):
        from suite.rules import publishing

        found = publishing.waits([
            {"at": "2026-11-27T12:00:00Z", "text": "INFO x: build waits: cluster cap 1 "
                                                   "tenant=team_a waiting=2"},
            {"at": "2026-11-27T12:00:01Z", "text": '{"fields":{"message":"build waits: cluster '
                                                   'cap 1","tenant":"team_b"}}'},
            {"at": "2026-11-27T12:00:02Z", "text": "build waits: cluster cap 1"},
            {"at": None, "text": "build waits: cluster cap 1 tenant=team_c"},
        ])
        self.assertEqual([who for who, _ in found], ["team_a", "team_b", ""])


class NeverStuckTest(unittest.TestCase):
    def test_holds_on_the_healthy_snapshot(self):
        verdict = judge(healthy(), "publishing.build_never_stuck")
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)
        self.assertIn("1 rows building, each with a recent heartbeat", verdict.evidence)
        self.assertIn("1 rows put back to pending", verdict.evidence)

    def test_a_row_building_with_an_old_heartbeat_is_broken(self):
        # The Job died in a disturbance and nothing ended its row.
        data = healthy()
        rows(data, "team_b")[1]["build_claimed_at"] = "2026-11-27T12:05:00.000"
        verdict = judge(data, "publishing.build_never_stuck")
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertEqual(verdict.details, ["team_b: standing-target-rust 0.1.3 is building, and "
                                           "its last heartbeat was 900 s ago"])

    def test_a_row_building_with_no_heartbeat_is_broken(self):
        data = healthy()
        rows(data, "team_b")[1]["build_claimed_at"] = None
        self.assertEqual(judge(data, "publishing.build_never_stuck").state, engine.BROKEN)

    def test_a_failed_row_with_no_reason_is_broken(self):
        data = healthy()
        rows(data, "team_a")[1]["build_error"] = " "
        verdict = judge(data, "publishing.build_never_stuck")
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("failed with no reason", verdict.details[0])

    def test_a_row_failed_by_its_job_with_the_reason_is_no_fault(self):
        data = healthy()
        row = rows(data, "team_b")[1]
        row["build_status"] = "failed"
        row["build_error"] = "the build Job failed: OOMKilled (exit 137), memory limit 6Gi"
        verdict = judge(data, "publishing.build_never_stuck")
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)
        self.assertIn("1 rows failed by their Job", verdict.evidence)

    def test_a_server_restart_or_postgres_away_is_tolerated(self):
        registry = rules.load()
        rule = next(rule for rule in registry.rules if rule.id == "publishing.build_never_stuck")
        self.assertEqual(set(rule.tolerates), {"postgres_away", "restart_server"})
        # kill_agent does not touch a build Job: no tolerance for it.
        self.assertNotIn("kill_agent", rule.tolerates)

    def test_the_database_away_is_cannot_judge(self):
        data = copy.deepcopy(healthy())
        for tenant in data["tenants"].values():
            tenant["db"]["build_rows"] = {"error": "psql: connection refused"}
        self.assertEqual(judge(data, "publishing.build_never_stuck").state, engine.UNKNOWN)


if __name__ == "__main__":
    unittest.main()
