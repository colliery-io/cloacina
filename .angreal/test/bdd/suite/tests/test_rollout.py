"""The images of a standing bring-up and the roll to them (CLOACINA-T-1293),
with a fake registry, fake pods and a fake git. Nothing here runs docker,
kubectl or git, or reaches a registry."""

from __future__ import annotations

import os
import subprocess
import tempfile
import unittest

from suite import disturb, engine, report, rollout, rules, sources

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")

NS = "cloacina-bdd-standing"
OLD = "sha256:" + "a" * 64
NEW = "sha256:" + "b" * 64
REG = "registry:5000"


def ref(name, tag, digest):
    return f"{REG}/{name}:{tag}@{digest}"


def pod(name, namespace, image, image_id="", ready=True, owner="ReplicaSet", deleting=False,
        phase="Running", container="main"):
    meta = {"name": name, "namespace": namespace}
    if owner:
        meta["ownerReferences"] = [{"kind": owner, "name": f"{name}-owner"}]
    if deleting:
        meta["deletionTimestamp"] = "2026-12-02T00:00:00Z"
    status = {"phase": phase, "containerStatuses": []}
    if image_id is not None:
        status["containerStatuses"].append({"name": container, "imageID": image_id, "ready": ready})
    return {"metadata": meta, "spec": {"containers": [{"name": container, "image": image}]},
            "status": status}


def deployment(name, namespace, containers, env=()):
    return {"metadata": {"name": name, "namespace": namespace},
            "spec": {"template": {"spec": {"containers": [
                dict({"name": cname, "image": image}, env=[{"name": k, "value": v} for k, v in env])
                for cname, image in containers]}}}}


class Clock:
    def __init__(self, now=1_800_000_000.0):
        self.now = now

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.now += max(seconds, 0.001)


class FakeAnswer:
    def __init__(self, headers):
        self.headers = headers

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


class FakeRegistry:
    def __init__(self, headers=None, fail=None):
        self.headers = headers or {}
        self.fail = fail
        self.requests = []

    def __call__(self, request, timeout=None):
        self.requests.append(request)
        if self.fail is not None:
            raise self.fail
        return FakeAnswer(self.headers)


class TagTest(unittest.TestCase):
    def test_the_tag_is_the_commit_and_says_when_the_tree_has_changes(self):
        revision = "1b78439b" + "c" * 32
        self.assertEqual(rollout.commit_tag(revision, False), "1b78439bcccc")
        self.assertEqual(rollout.commit_tag(revision, True), "1b78439bcccc-dirty")
        with self.assertRaises(rollout.RolloutError):
            rollout.commit_tag("not a commit", False)

    def test_a_given_tag_wins_and_skip_build_keeps_the_old_tag(self):
        revision = "d" * 40
        self.assertEqual(rollout.choose_tag("mine", False, revision, False), "mine")
        self.assertEqual(rollout.choose_tag("", True, revision, False), rollout.DEFAULT_TAG)
        self.assertEqual(rollout.choose_tag("", False, revision, True), "d" * 12 + "-dirty")

    def test_the_commit_and_the_changes_come_from_git(self):
        calls = []

        def run(argv, **kwargs):
            calls.append(argv)
            out = "e" * 40 + "\n" if "rev-parse" in argv else " M standing.py\n"
            return subprocess.CompletedProcess(argv, 0, stdout=out, stderr="")

        self.assertEqual(rollout.git_commit("/checkout", run=run), ("e" * 40, True))
        self.assertEqual(calls[0], ["git", "-C", "/checkout", "rev-parse", "HEAD"])


class RefTest(unittest.TestCase):
    def test_a_registry_port_is_not_a_tag_and_the_digest_stays_with_the_tag(self):
        pinned = ref("cloacina-server", "abc", NEW)
        self.assertEqual(rollout.parse_ref(pinned), (f"{REG}/cloacina-server", "abc", NEW))
        self.assertEqual(rollout.split_ref(pinned), (f"{REG}/cloacina-server", f"abc@{NEW}"))
        self.assertEqual(rollout.split_ref(f"{REG}/cloacina-compiler:x"),
                         (f"{REG}/cloacina-compiler", "x"))
        self.assertEqual(rollout.parse_ref(f"{REG}/cloacina-agent"), (f"{REG}/cloacina-agent", "", ""))
        with self.assertRaises(rollout.RolloutError):
            rollout.split_ref(f"{REG}/cloacina-agent@{NEW}")

    def test_the_chart_joins_the_split_ref_back(self):
        pinned = ref("cloacina-compiler", "abc-dirty", NEW)
        repository, tag = rollout.split_ref(pinned)
        self.assertEqual(f"{repository}:{tag}", pinned)

    def test_the_digest_of_a_ref_and_of_an_image_id(self):
        self.assertEqual(rollout.digest_of(ref("cloacina-agent", "t", NEW)), NEW)
        self.assertEqual(rollout.digest_of(f"{REG}/cloacina-agent@{NEW}"), NEW)
        self.assertEqual(rollout.digest_of(f"docker-pullable://{REG}/cloacina-agent@{NEW}"), NEW)
        self.assertEqual(rollout.digest_of(NEW), NEW)
        self.assertEqual(rollout.digest_of(f"{REG}/cloacina-agent:t"), "")
        self.assertEqual(rollout.digest_of(""), "")
        self.assertEqual(rollout.image_name(ref("cloacina-agent", "t", NEW)), "cloacina-agent")

    def test_a_pinned_ref_needs_a_digest(self):
        self.assertEqual(rollout.pinned_ref(REG, "cloacina-server", "t", NEW),
                         ref("cloacina-server", "t", NEW))
        with self.assertRaises(rollout.RolloutError):
            rollout.pinned_ref(REG, "cloacina-server", "t", "")


class DigestTest(unittest.TestCase):
    def test_the_digest_is_the_registrys_header_for_the_tag(self):
        registry = FakeRegistry({"Docker-Content-Digest": NEW})
        self.assertEqual(rollout.registry_digest("localhost:5050", "cloacina-agent", "t", registry), NEW)
        request = registry.requests[0]
        self.assertEqual(request.get_method(), "HEAD")
        self.assertEqual(request.full_url, "http://localhost:5050/v2/cloacina-agent/manifests/t")
        self.assertIn("application/vnd.oci.image.index.v1+json", request.get_header("Accept"))

    def test_no_digest_or_no_registry_stops_the_bring_up(self):
        with self.assertRaises(rollout.RolloutError):
            rollout.registry_digest("localhost:5050", "cloacina-agent", "t", FakeRegistry({}))
        with self.assertRaises(rollout.RolloutError):
            rollout.registry_digest("localhost:5050", "cloacina-agent", "t",
                                    FakeRegistry(fail=OSError("refused")))


class ChooseRefTest(unittest.TestCase):
    def test_a_new_image_gets_the_new_ref(self):
        live = {ref("cloacina-server", "old", OLD)}
        new = ref("cloacina-server", "new", NEW)
        self.assertEqual(rollout.choose_ref(new, live), new)

    def test_the_same_image_under_another_commit_keeps_the_live_ref(self):
        live = {ref("cloacina-server", "old", NEW), ref("cloacina-agent", "old", NEW)}
        self.assertEqual(rollout.choose_ref(ref("cloacina-server", "new", NEW), live),
                         ref("cloacina-server", "old", NEW))

    def test_an_old_ref_with_no_digest_is_not_kept(self):
        live = {f"{REG}/cloacina-server:bdd-standing"}
        new = ref("cloacina-server", "new", NEW)
        self.assertEqual(rollout.choose_ref(new, live), new)

    def test_live_refs_are_the_containers_and_the_actuators_image_settings(self):
        server = deployment("bdd-standing-cloacina-server", NS,
                            [("cloacina-server", ref("cloacina-server", "t", NEW))],
                            env=[("CLOACINA_AGENT_IMAGE", ref("cloacina-agent", "t", NEW)),
                                 ("CLOACINA_TENANT_COMPILER_IMAGE", ref("cloacina-compiler", "t", NEW)),
                                 ("RUST_LOG", "info")])
        self.assertEqual(rollout.live_refs([server]), {
            ref("cloacina-server", "t", NEW), ref("cloacina-agent", "t", NEW),
            ref("cloacina-compiler", "t", NEW)})


class ImageUpdatesTest(unittest.TestCase):
    def test_a_deployment_on_the_wanted_image_is_not_changed(self):
        agent = deployment("cloacina-agent", "cloacina-tenant-team-a",
                           [("cloacina-agent", ref("cloacina-agent", "t", NEW))])
        self.assertEqual(rollout.image_updates(agent, {"cloacina-agent": ref("cloacina-agent", "t", NEW)}), [])

    def test_a_deployment_on_another_image_gets_the_wanted_one(self):
        agent = deployment("cloacina-agent", "cloacina-tenant-team-a",
                           [("cloacina-agent", f"{REG}/cloacina-agent:bdd-standing"),
                            ("sidecar", "busybox:1")])
        wanted = {"cloacina-agent": ref("cloacina-agent", "t", NEW)}
        self.assertEqual(rollout.image_updates(agent, wanted),
                         [f"cloacina-agent={ref('cloacina-agent', 't', NEW)}"])


class PodsTest(unittest.TestCase):
    expected = {"cloacina-server": NEW, "cloacina-agent": NEW, "cloacina-compiler": NEW}

    def test_pods_on_the_old_image_are_stale_and_fail_the_check(self):
        pods = [
            pod("server-1", NS, f"{REG}/cloacina-server:bdd-standing", f"{REG}/cloacina-server@{OLD}"),
            pod("agent-1", "cloacina-tenant-team-a", f"{REG}/cloacina-agent:bdd-standing",
                f"{REG}/cloacina-agent@{OLD}"),
        ]
        self.assertEqual(rollout.stale_pods(pods, self.expected, NS),
                         [f"{NS}/server-1", "cloacina-tenant-team-a/agent-1"])
        problems, counts = rollout.judge(pods, self.expected, NS)
        self.assertEqual(len(problems), 3)
        self.assertIn("no server pod runs", problems[-1])
        self.assertEqual(counts["cloacina-server"], 0)

    def test_pods_on_the_pushed_digest_pass(self):
        pods = [
            pod("server-1", NS, ref("cloacina-server", "t", NEW), f"{REG}/cloacina-server@{NEW}"),
            pod("server-2", NS, ref("cloacina-server", "t", NEW), f"{REG}/cloacina-server@{NEW}"),
            pod("agent-1", "cloacina-tenant-team-a", ref("cloacina-agent", "t", NEW),
                f"{REG}/cloacina-agent@{NEW}"),
            pod("compiler", "cloacina-tenant-team-a", ref("cloacina-compiler", "t", NEW),
                f"{REG}/cloacina-compiler@{NEW}"),
        ]
        self.assertEqual(rollout.stale_pods(pods, self.expected, NS), [])
        problems, counts = rollout.judge(pods, self.expected, NS)
        self.assertEqual(problems, [])
        self.assertEqual(counts, {"cloacina-server": 2, "cloacina-agent": 1, "cloacina-compiler": 1})

    def test_a_pod_not_started_or_not_ready_is_not_stale_but_not_done(self):
        pods = [
            pod("server-1", NS, ref("cloacina-server", "t", NEW), f"{REG}/cloacina-server@{NEW}"),
            pod("agent-1", "cloacina-tenant-team-a", ref("cloacina-agent", "t", NEW), "", ready=False),
            pod("agent-2", "cloacina-tenant-team-a", ref("cloacina-agent", "t", NEW),
                f"{REG}/cloacina-agent@{NEW}", ready=False),
        ]
        self.assertEqual(rollout.stale_pods(pods, self.expected, NS), [])
        problems, _ = rollout.judge(pods, self.expected, NS)
        self.assertEqual(len(problems), 2)
        self.assertIn("no image yet", problems[0])
        self.assertIn("not ready", problems[1])

    def test_pods_going_away_ended_or_not_of_a_replicaset_or_elsewhere_are_not_judged(self):
        old_server = f"{REG}/cloacina-server@{OLD}"
        pods = [
            pod("server-new", NS, ref("cloacina-server", "t", NEW), f"{REG}/cloacina-server@{NEW}"),
            pod("server-old", NS, "x/cloacina-server:old", old_server, deleting=True),
            pod("probe", NS, "x/cloacina-agent:old", f"{REG}/cloacina-agent@{OLD}", owner=None),
            pod("done", NS, "x/cloacina-agent:old", f"{REG}/cloacina-agent@{OLD}", phase="Succeeded"),
            pod("other", "kube-system", "x/cloacina-agent:old", f"{REG}/cloacina-agent@{OLD}"),
            pod("postgres", NS, "postgres:16", "docker.io/library/postgres@" + OLD),
        ]
        self.assertEqual(rollout.judge(pods, self.expected, NS)[0], [])
        self.assertEqual(rollout.server_pods(pods, NS), [f"{NS}/server-new"])

    def test_the_wait_ends_when_the_pods_have_rolled_or_the_time_is_up(self):
        clock = Clock()
        readings = [
            [pod("server-1", NS, "x/cloacina-server:old", f"{REG}/cloacina-server@{OLD}")],
            None,
            [pod("server-2", NS, ref("cloacina-server", "t", NEW), f"{REG}/cloacina-server@{NEW}")],
        ]
        problems, counts = rollout.wait_for_images(lambda: readings.pop(0), {"cloacina-server": NEW}, NS,
                                                   timeout_s=60, clock=clock, sleep=clock.sleep)
        self.assertEqual(problems, [])
        self.assertEqual(counts, {"cloacina-server": 1})

        clock = Clock()
        stuck = [pod("server-1", NS, "x/cloacina-server:old", f"{REG}/cloacina-server@{OLD}")]
        problems, _ = rollout.wait_for_images(lambda: stuck, {"cloacina-server": NEW}, NS,
                                              timeout_s=60, clock=clock, sleep=clock.sleep)
        self.assertTrue(problems)
        self.assertGreaterEqual(clock.now, 1_800_000_060.0)


class NoChangeTest(unittest.TestCase):
    def test_a_bring_up_with_no_image_change_changes_no_deployment_and_plans_no_roll(self):
        """The same digests under a new commit tag: the refs stay, nothing is
        set, no pod is stale, so nothing restarts and no window is written."""
        digests = {name: NEW for name in rollout.IMAGES}
        live_server = deployment("bdd-standing-cloacina-server", NS,
                                 [("cloacina-server", ref("cloacina-server", "c1", NEW))],
                                 env=[("CLOACINA_AGENT_IMAGE", ref("cloacina-agent", "c1", NEW)),
                                      ("CLOACINA_TENANT_COMPILER_IMAGE", ref("cloacina-compiler", "c1", NEW))])
        live_agent = deployment("cloacina-agent", "cloacina-tenant-team-a",
                                [("cloacina-agent", ref("cloacina-agent", "c1", NEW))])
        live = rollout.live_refs([live_server, live_agent])
        refs = {name: rollout.choose_ref(rollout.pinned_ref(REG, name, "c2", digests[name]), live)
                for name in rollout.IMAGES}
        self.assertEqual(refs[rollout.SERVER], ref("cloacina-server", "c1", NEW))
        self.assertEqual(rollout.image_updates(live_agent, {rollout.AGENT: refs[rollout.AGENT]}), [])
        pods = [pod("server-1", NS, refs[rollout.SERVER], f"{REG}/cloacina-server@{NEW}")]
        self.assertEqual(rollout.stale_pods(pods, digests, NS), [])


class FakeLock:
    def __init__(self, free_after=0):
        self.free_after = free_after
        self.tries = 0
        self.held = False

    def take(self, what):
        self.tries += 1
        if self.tries > self.free_after:
            self.held = True
            return True
        return False

    def release(self):
        self.held = False


class RollTest(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.mkdtemp(prefix="rollout-test-")
        self.clock = Clock()
        self.record = disturb.Record(os.path.join(self.folder, "disturbances.jsonl"),
                                     os.path.join(self.folder, "disturbance-log.jsonl"), clock=self.clock)

    def windows(self):
        with open(self.record.path, encoding="utf-8") as handle:
            return engine.read_windows(handle.readlines())

    def test_a_planned_roll_is_a_window_of_the_record_and_holds_the_lock(self):
        lock = FakeLock(free_after=2)
        roll = rollout.Roll(self.record, lock, clock=self.clock, sleep=self.clock.sleep)
        roll.begin("server, agents and compilers", commit="abc")
        self.assertTrue(lock.held)
        self.assertEqual(lock.tries, 3)
        self.assertEqual([w.kind for w in self.windows()], [engine.ROLL])
        self.assertIsNone(self.windows()[0].end)
        self.clock.sleep(120)
        roll.end("rolled to the new images", commit="abc")
        self.assertFalse(lock.held)
        window = self.windows()[0]
        self.assertEqual(window.settle_until - window.end, rollout.ROLL_SETTLE_SECONDS)
        self.assertEqual(window.extra["commit"], "abc")
        self.assertEqual(self.record.open_entries(), [])

    def test_a_disturbance_that_keeps_the_lock_stops_the_roll(self):
        roll = rollout.Roll(self.record, FakeLock(free_after=10**6), clock=self.clock, sleep=self.clock.sleep)
        with self.assertRaises(rollout.RolloutError):
            roll.begin("server", wait_s=60)
        self.assertFalse(os.path.exists(self.record.path))

    def test_a_roll_waits_for_a_disturbance_to_settle_and_keeps_the_lock(self):
        # CLOACINA-T-1392: a roll in the settle window of a Postgres outage
        # cannot be judged on its own.
        away = self.record.open("postgres_away", "postgres")
        self.record.close(away, "Postgres back", 600)
        lock = FakeLock()
        roll = rollout.Roll(self.record, lock, clock=self.clock, sleep=self.clock.sleep)
        settled = self.clock.now + 600
        roll.begin("server, agents and compilers")
        self.assertTrue(lock.held)
        self.assertEqual(lock.tries, 1)
        mine = [w for w in self.windows() if w.kind == engine.ROLL]
        self.assertEqual(len(mine), 1)
        self.assertGreaterEqual(mine[0].start, settled)

    def test_a_disturbance_that_does_not_settle_in_time_stops_the_roll(self):
        self.record.open("postgres_away", "postgres")
        lock = FakeLock()
        roll = rollout.Roll(self.record, lock, clock=self.clock, sleep=self.clock.sleep)
        with self.assertRaises(rollout.RolloutError):
            roll.begin("server", wait_s=60)
        self.assertFalse(lock.held)
        self.assertEqual([w.kind for w in self.windows()], ["postgres_away"])

    def test_a_restart_with_no_window_gets_one_from_the_upgrade(self):
        roll = rollout.Roll(self.record, FakeLock(), clock=self.clock, sleep=self.clock.sleep)
        start = self.clock.now - 300
        roll.after_the_fact(start, "server", "server pods restarted with no window open")
        window = self.windows()[0]
        self.assertEqual((window.kind, window.start, window.end), (engine.ROLL, start, self.clock.now))

    def test_every_rule_tolerates_a_roll(self):
        rule = engine.Rule("x", "failure.server_restart", "Failure", lambda s: None, tolerates=(),
                           about="x")
        window = engine.Window(engine.ROLL, 100.0, 200.0, 1100.0)
        entry = engine.Ledger().record(rule, engine.broken("a pod restarted"), 150.0, windows=[window])
        self.assertEqual(entry["state"], engine.SHOW_DISTURBED)
        entry = engine.Ledger().record(rule, engine.broken("a pod restarted"), 1200.0, windows=[window])
        self.assertEqual(entry["state"], engine.SHOW_BROKEN)

    def test_the_runner_closes_a_roll_left_open(self):
        entry = self.record.open(engine.ROLL, "server")

        class Holder:
            record = self.record

        closed = disturb.Runner._close(Holder(), entry, "closed by the runner after it was left open")
        self.assertEqual(engine.parse_time(closed["settle_until"]) - engine.parse_time(closed["end"]),
                         disturb.SETTLE_SECONDS["restart_server"])
        self.assertNotIn(engine.ROLL, disturb.KINDS)


class DeployedTest(unittest.TestCase):
    def test_the_record_names_the_commit_and_the_report_shows_it(self):
        folder = tempfile.mkdtemp(prefix="rollout-deployed-")
        path = os.path.join(folder, "deployed.json")
        refs = {name: ref(name, "abc", NEW) for name in rollout.IMAGES}
        record = rollout.deployed_record("abc" + "0" * 37, True, "abc", refs,
                                         {name: NEW for name in rollout.IMAGES}, 1_800_000_000.0)
        rollout.write_deployed(path, record)
        self.assertEqual(rollout.read_deployed(path), record)
        self.assertIsNone(rollout.read_deployed(os.path.join(folder, "missing.json")))
        line = rollout.describe(record)
        self.assertIn("abc" + "0" * 37, line)
        self.assertIn("with changes not committed", line)
        self.assertIn(f"cloacina-agent {NEW}", line)
        self.assertEqual(rollout.describe(None), "tested commit: not recorded")

        data = sources.read_snapshot(HEALTHY)
        data["deployed"] = record
        registry = rules.load()
        ledger = engine.Ledger()
        snapshot = engine.Snapshot(data)
        results = engine.judge_all(registry, ledger, snapshot)
        made = report.build(registry, ledger, results, snapshot, interval_s=60)
        self.assertEqual(made["deployed"], record)
        self.assertIn("abc" + "0" * 37, report.render(made))


if __name__ == "__main__":
    unittest.main()
