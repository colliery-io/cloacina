"""The chapter upgrade (CLOACINA-T-1046): the choice of the previous release,
the promise's rule on rolling upgrades, the pins, and how the checks read what
the upgrade recorded. No server, no cluster."""

from __future__ import annotations

import http.client
import io
import os
import sys
import unittest
import urllib.error
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
BDD = os.path.dirname(os.path.dirname(HERE))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(BDD)))

# The folder that holds the `bdd` package.
sys.path.insert(0, os.path.dirname(BDD))

from bdd import api_forward, chapters, gherkin, upgrade_plan  # noqa: E402
from bdd import upgrade_steps as chapter  # noqa: E402
from bdd.upgrade_world import UpgradeWorld  # noqa: E402
from bdd.world import PublishWorld  # noqa: E402

TAGS = ["v0.11.1", "v0.12.0", "v0.13.0", "v0.13.1", "v1.0.0", "v0.14.0-rc1", "nightly"]


class PreviousTest(unittest.TestCase):
    def test_the_newest_older_tag_of_the_same_major(self):
        self.assertEqual(upgrade_plan.default_previous(TAGS, "0.14.0"), "v0.13.1")

    def test_a_tag_of_the_build_version_counts_when_head_is_past_it(self):
        self.assertEqual(upgrade_plan.default_previous(TAGS, "0.13.1"), "v0.13.1")

    def test_the_tag_on_head_is_the_build_itself(self):
        self.assertEqual(upgrade_plan.default_previous(TAGS, "0.13.1", ["v0.13.1"]), "v0.13.0")

    def test_main_before_the_first_rolling_release(self):
        self.assertEqual(upgrade_plan.default_previous(["v0.11.1", "v0.12.0"], "0.12.0", ["v0.12.0"]),
                         "v0.11.1")

    def test_no_tag(self):
        self.assertIsNone(upgrade_plan.default_previous([], "0.13.0"))

    def test_another_major_is_never_the_previous(self):
        self.assertEqual(upgrade_plan.default_previous(TAGS, "1.2.0"), "v1.0.0")


class RollingTest(unittest.TestCase):
    def test_from_0_13_on(self):
        self.assertEqual(upgrade_plan.rolling_allowed("v0.13.0", "0.14.0"), (True, ""))
        self.assertEqual(upgrade_plan.rolling_allowed("v0.13.0", "0.13.0"), (True, ""))

    def test_0_12_to_0_13_is_a_full_stop(self):
        allowed, reason = upgrade_plan.rolling_allowed("v0.12.0", "0.13.0")
        self.assertFalse(allowed)
        self.assertIn("full stop", reason)

    def test_one_minor_at_a_time(self):
        allowed, reason = upgrade_plan.rolling_allowed("v0.13.2", "0.15.0")
        self.assertFalse(allowed)
        self.assertIn("one minor at a time", reason)

    def test_no_previous(self):
        self.assertFalse(upgrade_plan.rolling_allowed(None, "0.13.0")[0])

    def test_another_major(self):
        self.assertFalse(upgrade_plan.rolling_allowed("v0.14.0", "1.0.0")[0])


class PinsTest(unittest.TestCase):
    CARGO = (
        '[dependencies]\n'
        'cloacina-macros = "0.12"\n'
        'cloacina-workflow = { version = "0.12", features = ["packaged"] }\n'
        'cloacina-workflow-plugin = "0.12"\n'
        'serde_json = "1.0"\n'
        '[build-dependencies]\n'
        'cloacina-build = "0.12"\n'
    )

    def test_each_cloacina_dependency_gets_the_pin(self):
        text = upgrade_plan.rewrite_pins(self.CARGO, "0.13")
        self.assertEqual(text.count('"0.13"'), 4)
        self.assertIn('serde_json = "1.0"', text)
        self.assertIn('features = ["packaged"]', text)

    def test_the_rust_fixture_has_pins_to_rewrite(self):
        path = os.path.join(ROOT, "examples", "fixtures", "standing-rollup-rust", "Cargo.toml")
        with open(path, encoding="utf-8") as handle:
            text = upgrade_plan.rewrite_pins(handle.read(), "0.13")
        self.assertIn('cloacina-workflow-plugin = "0.13"', text)

    def test_a_cargo_toml_with_no_pin_is_refused(self):
        with self.assertRaises(ValueError):
            upgrade_plan.rewrite_pins('serde = "1"\n', "0.13")

    def test_minor_pin(self):
        self.assertEqual(upgrade_plan.minor_pin("v0.13.2"), "0.13")


class TreeTest(unittest.TestCase):
    def test_the_workspace_version(self):
        with open(os.path.join(ROOT, "Cargo.toml"), encoding="utf-8") as handle:
            version = upgrade_plan.workspace_version(handle.read())
        self.assertIsNotNone(upgrade_plan.parse_version(version))

    def test_the_plugin_interface_of_the_tree(self):
        path = os.path.join(ROOT, "crates", "cloacina-workflow-plugin", "src", "lib.rs")
        with open(path, encoding="utf-8") as handle:
            self.assertGreater(upgrade_plan.plugin_interface_version(handle.read()), 0)

    def test_the_newest_migration_of_the_tree(self):
        folder = os.path.join(ROOT, "crates", "cloacina-storage", "src", "database", "migrations", "postgres")
        newest = upgrade_plan.newest_migration(os.listdir(folder))
        self.assertTrue(newest.isdigit())
        self.assertEqual(upgrade_plan.newest_migration(["001_a", "089_b", "010_c", "README"]), "089")

    def test_the_cli_asset_names_of_the_release_workflow(self):
        self.assertEqual(upgrade_plan.cli_asset("v0.13.0", "Linux", "x86_64"),
                         "cloacinactl-v0.13.0-x86_64-unknown-linux-gnu.tar.gz")
        self.assertEqual(upgrade_plan.cli_asset("v0.13.0", "Darwin", "arm64"),
                         "cloacinactl-v0.13.0-aarch64-apple-darwin.tar.gz")
        path = os.path.join(ROOT, ".github", "workflows", "release-artifacts.yml")
        with open(path, encoding="utf-8") as handle:
            self.assertIn('asset="cloacinactl-${tag}-${{ matrix.target }}.tar.gz"', handle.read())


class ChecksTest(unittest.TestCase):
    def test_minute_fires(self):
        self.assertEqual(upgrade_plan.minute_fires(30, 200), [60, 120, 180])
        self.assertEqual(upgrade_plan.minute_fires(60, 120), [60, 120])

    def test_missing_and_doubled_fires(self):
        missing, doubled = upgrade_plan.judge_fires([60, 120, 120, 240], [60, 120, 180, 240])
        self.assertEqual(missing, [180])
        self.assertEqual(doubled, [120])

    def test_probe_lines(self):
        lines = ["99 200", "100 200", "101 503", "102 000", "garbage", "200 503"]
        self.assertEqual(upgrade_plan.probe_failures(lines, 100, 150), ["101 503", "102 000"])
        self.assertEqual(upgrade_plan.probe_count(lines, 100, 150), 3)

    def test_allowed_probe_misses(self):
        # CLOACINA-T-1501: the replicas of a release before 0.13.1 stop with
        # no preStop delay; one probe of the roll may get no answer.
        self.assertEqual(upgrade_plan.allowed_probe_misses("v0.13.0"), 1)
        self.assertEqual(upgrade_plan.allowed_probe_misses("0.12.0"), 1)
        self.assertEqual(upgrade_plan.allowed_probe_misses("v0.13.1"), 0)
        self.assertEqual(upgrade_plan.allowed_probe_misses("0.14.0"), 0)
        self.assertEqual(upgrade_plan.allowed_probe_misses("main"), 0)

    def test_sql_errors(self):
        log = "\n".join([
            "2026-12-01T00:00:00Z INFO server ready",
            'ERROR query failed: column "priority" does not exist',
            "ERROR db: duplicate key value violates unique constraint \"x\"",
            "WARN agent heartbeat late",
        ])
        self.assertEqual(len(upgrade_plan.sql_errors(log)), 2)


class FeatureTest(unittest.TestCase):
    def test_every_step_has_one_definition(self):
        feature = chapters.load_features(chapters.find("upgrade"), ROOT)[0]
        problems, _notes = gherkin.check(feature, chapter.steps)
        self.assertEqual(problems, [])

    def test_each_check_of_the_task_has_a_scenario(self):
        feature = chapters.load_features(chapters.find("upgrade"), ROOT)[0]
        names = " ".join(s.name for s in feature.scenarios)
        for words in ("Migrations", "logs no SQL error", "long task", "schedule fires",
                      "Agents of the previous release", "Packages of the previous release",
                      "cloacinactl", "after the upgrade finishes"):
            self.assertIn(words, names)

    def test_on_another_world_the_chapter_cannot_judge(self):
        feature = chapters.load_features(chapters.find("upgrade"), ROOT)[0]

        class Other:
            def note(self, fact):
                pass

        results = gherkin.run(feature, chapter.steps, Other(), only={3}, log=lambda *_: None)
        self.assertEqual(results[0].outcome, gherkin.CANNOT_JUDGE)


# --- The full stop (CLOACINA-T-1368) ------------------------------------------------------

class FullStopTest(unittest.TestCase):
    def test_0_12_to_0_13_is_a_full_stop_the_promise_covers(self):
        self.assertEqual(upgrade_plan.full_stop_allowed("v0.12.0", "0.13.0"), (True, ""))
        self.assertEqual(upgrade_plan.allowed("full-stop", "v0.12.0", "0.13.0"), (True, ""))
        self.assertFalse(upgrade_plan.allowed("rolling", "v0.12.0", "0.13.0")[0])

    def test_one_minor_at_a_time_and_the_same_major(self):
        self.assertIn("one minor at a time", upgrade_plan.full_stop_allowed("v0.11.1", "0.13.0")[1])
        self.assertFalse(upgrade_plan.full_stop_allowed("v0.14.0", "1.0.0")[0])
        self.assertFalse(upgrade_plan.full_stop_allowed("v0.14.0", "0.13.0")[0])
        self.assertFalse(upgrade_plan.full_stop_allowed(None, "0.13.0")[0])

    def test_an_unknown_mode_is_refused(self):
        with self.assertRaises(ValueError):
            upgrade_plan.allowed("blue-green", "v0.13.0", "0.14.0")


class PreviousReleaseTest(unittest.TestCase):
    """What the fixtures and the driver change for a release before 0.13.0."""

    def _fixture(self, *parts):
        with open(os.path.join(ROOT, "examples", "fixtures", *parts), encoding="utf-8") as handle:
            return handle.read()

    def test_the_rust_fixture_for_0_12_has_its_pins_and_no_rust_version(self):
        text = upgrade_plan.previous_cargo_toml(
            self._fixture("standing-rollup-rust", "Cargo.toml"), "0.12.0")
        self.assertIn('cloacina-workflow-plugin = "0.12"', text)
        self.assertNotIn("rust-version", text)
        self.assertIn('edition = "2024"', text)

    def test_the_rust_fixture_for_0_13_keeps_its_rust_version(self):
        text = upgrade_plan.previous_cargo_toml(
            self._fixture("standing-rollup-rust", "Cargo.toml"), "0.13.0")
        self.assertIn('cloacina-workflow-plugin = "0.13"', text)
        self.assertIn("rust-version", text)

    def test_the_python_fixture_for_0_12_has_no_task_timeout(self):
        source = self._fixture("standing-hold-py", "workflow", "standing_hold", "tasks.py")
        self.assertIn("timeout_seconds=", source)
        text = upgrade_plan.previous_tasks_py(source, "0.12.0")
        self.assertNotIn("timeout_seconds", text)
        self.assertIn("@cloaca.task(dependencies=[], retry_attempts=0)", text)
        self.assertEqual(upgrade_plan.previous_tasks_py(source, "0.13.0"), source)

    def test_the_agent_key_role_and_the_long_hold(self):
        self.assertEqual(upgrade_plan.agent_key_role("0.12.0"), "read")
        self.assertEqual(upgrade_plan.agent_key_role("0.13.0"), "agent")
        self.assertEqual(upgrade_plan.long_hold_seconds("0.12.0", 600), 240)
        self.assertEqual(upgrade_plan.long_hold_seconds("0.13.0", 600), 600)

    def test_the_values_of_a_0_12_install_say_nothing_of_external_agents(self):
        values = "fleet:\n  actuator: none\n  externalAgents: true\n  agentImage: x\n"
        self.assertEqual(upgrade_plan.previous_values(values, "0.12.0"),
                         "fleet:\n  actuator: none\n  agentImage: x\n")
        self.assertEqual(upgrade_plan.previous_values(values, "0.13.0"), values)

    def test_the_first_start_lines(self):
        log = "\n".join([
            "[pod/a] 2026-12-04T00:00:01Z INFO global tables moved to cloacina_global tables=9",
            "[pod/a] 2026-12-04T00:00:02Z INFO tenant schema migrations checked tenants=2",
            "[pod/b] 2026-12-04T00:00:03Z INFO tenant schema migrations checked tenants=2",
            "[pod/b] INFO server ready",
        ])
        found = upgrade_plan.first_start_lines(log)
        self.assertEqual(len(found["moved"]), 1)
        self.assertEqual(len(found["migrated"]), 2)

    def test_the_server_logs_the_first_start_lines(self):
        path = os.path.join(ROOT, "crates", "cloacina-server-fleet", "src", "startup_migrations.rs")
        with open(path, encoding="utf-8") as handle:
            source = handle.read()
        for words in upgrade_plan.FIRST_START.values():
            self.assertIn(f'"{words}"', source)


class FiresAcrossStopTest(unittest.TestCase):
    # Minutes 60 .. 900; the servers stop at 400 and fire again from 720.
    START, END, STOP = 60, 900, 400

    def _judge(self, fired, policy="skip"):
        return upgrade_plan.judge_fires_across_stop(fired, self.START, self.END, self.STOP, policy)

    def test_skip_one_due_fire_then_a_gap_then_every_minute(self):
        fired = [60, 120, 180, 240, 300, 360, 420, 720, 780, 840, 900]
        missing, doubled, gap, resumed = self._judge(fired)
        self.assertEqual((missing, doubled), ([], []))
        self.assertEqual(gap, [480, 540, 600, 660])
        self.assertEqual(resumed, 720)

    def test_skip_when_the_minute_before_the_stop_may_be_the_due_fire(self):
        fired = [60, 120, 180, 240, 300, 360, 720, 780, 840, 900]
        missing, _doubled, gap, _resumed = self._judge(fired)
        # 360 is less than a minute before the stop: the old servers or the
        # new start fired it. The minutes rule cannot tell the two apart.
        self.assertEqual(missing, [])
        self.assertEqual(gap, [420, 480, 540, 600, 660])

    def test_a_minute_missing_before_the_stop_is_a_failure(self):
        fired = [60, 180, 240, 300, 360, 420, 720, 780, 840, 900]
        missing, _d, _g, _r = self._judge(fired)
        self.assertEqual(missing, [120])

    def test_a_second_gap_after_the_schedule_fired_again_is_a_failure(self):
        fired = [60, 120, 180, 240, 300, 360, 420, 720, 840, 900]
        missing, _d, gap, _r = self._judge(fired)
        self.assertEqual(missing, [780])
        self.assertEqual(gap, [480, 540, 600, 660])

    def test_a_schedule_that_never_fires_again(self):
        fired = [60, 120, 180, 240, 300, 360, 420]
        _m, _d, _g, resumed = self._judge(fired)
        self.assertIsNone(resumed)

    def test_run_all_lets_no_minute_go(self):
        fired = [60, 120, 180, 240, 300, 360, 420, 720, 780, 840, 900]
        missing, _d, gap, _r = self._judge(fired, "run_all")
        self.assertEqual(missing, [480, 540, 600, 660])
        self.assertEqual(gap, [])

    def test_a_doubled_fire(self):
        fired = [60, 120, 180, 240, 300, 360, 420, 420, 720, 780, 840, 900]
        self.assertEqual(self._judge(fired)[1], [420])


class FullStopFeatureTest(unittest.TestCase):
    def _feature(self):
        features = chapters.load_features(chapters.find("upgrade"), ROOT)
        return next(f for f in features if f.path.endswith("full_stop_upgrade.feature"))

    def test_every_step_has_one_definition(self):
        problems, _notes = gherkin.check(self._feature(), chapter.steps)
        self.assertEqual(problems, [])

    def test_the_checks_that_mean_something_across_a_stop_have_a_scenario(self):
        names = " ".join(s.name for s in self._feature().scenarios)
        for words in ("Migrations", "long task in flight across the stop", "catch-up policy",
                      "Agents of the previous release", "Packages of the previous release",
                      "cloacinactl", "after the upgrade finishes"):
            self.assertIn(words, names)
        self.assertNotIn("logs no SQL error", names)

    def test_the_long_task_starts_last_before_the_stop(self):
        first = self._feature().scenarios[0]
        self.assertIn("long task", first.steps[-2].text)

    def test_the_driver_has_a_feature_for_each_mode(self):
        for name in ("rolling_upgrade.feature", "full_stop_upgrade.feature"):
            self.assertTrue(os.path.exists(os.path.join(ROOT, "features", "upgrade", name)))


# --- The API through the roll (note n-16) --------------------------------------------

def _refused():
    return urllib.error.URLError(ConnectionRefusedError(61, "Connection refused"))


def _http(code):
    return urllib.error.HTTPError("http://127.0.0.1/x", code, "err", {}, io.BytesIO(b""))


class _Clock:
    def __init__(self):
        self.now = 1000.0

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


def _sequence(*outcomes):
    """A call that raises or returns each outcome in turn; counts its calls."""
    calls = []

    def fn():
        outcome = outcomes[len(calls)]
        calls.append(outcome)
        if isinstance(outcome, BaseException):
            raise outcome
        return outcome
    return fn, calls


class ConnectionErrorTest(unittest.TestCase):
    def test_a_dropped_or_refused_connection_is_a_connection_error(self):
        for exc in (http.client.RemoteDisconnected("closed"), ConnectionResetError(),
                    _refused(), TimeoutError()):
            self.assertTrue(api_forward.is_connection_error(exc), exc)

    def test_an_http_answer_is_not(self):
        self.assertFalse(api_forward.is_connection_error(_http(500)))
        self.assertFalse(api_forward.is_connection_error(ValueError("bad json")))

    def test_only_a_refused_connection_sent_nothing(self):
        self.assertTrue(api_forward.nothing_sent(_refused()))
        self.assertFalse(api_forward.nothing_sent(http.client.RemoteDisconnected("closed")))


class RetryTest(unittest.TestCase):
    def _call(self, fn, method, budget_s=180):
        clock = _Clock()
        retried = []
        result = api_forward.call(fn, method=method, budget_s=budget_s, on_retry=retried.append,
                                  clock=clock, sleep=clock.sleep)
        return result, retried

    def test_a_get_is_retried_after_the_pod_went(self):
        fn, calls = _sequence(http.client.RemoteDisconnected("closed"), _refused(), (200, {}))
        result, retried = self._call(fn, "GET")
        self.assertEqual(result, (200, {}))
        self.assertEqual(len(calls), 3)
        self.assertEqual(len(retried), 2)

    def test_a_post_is_not_sent_again_when_it_may_have_reached_the_server(self):
        fn, calls = _sequence(http.client.RemoteDisconnected("closed"), (201, {}))
        with self.assertRaises(http.client.RemoteDisconnected):
            self._call(fn, "POST")
        self.assertEqual(len(calls), 1)

    def test_a_post_is_retried_when_the_connection_was_refused(self):
        fn, calls = _sequence(_refused(), (201, {"execution_id": "e"}))
        result, _ = self._call(fn, "POST")
        self.assertEqual(result, (201, {"execution_id": "e"}))
        self.assertEqual(len(calls), 2)

    def test_a_server_error_is_not_retried(self):
        fn, calls = _sequence(_http(500), (200, {}))
        with self.assertRaises(urllib.error.HTTPError):
            self._call(fn, "GET")
        self.assertEqual(len(calls), 1)

    def test_a_server_that_stays_away_fails_when_the_budget_is_spent(self):
        fn, calls = _sequence(*[_refused()] * 100)
        with self.assertRaises(urllib.error.URLError):
            self._call(fn, "GET", budget_s=60)
        self.assertLess(len(calls), 100)
        self.assertGreater(len(calls), 3)


class _Proc:
    def __init__(self, pod):
        self.pod = pod
        self.code = None

    def poll(self):
        return self.code

    def terminate(self):
        self.code = -15

    def wait(self, timeout=None):
        return self.code

    def kill(self):
        self.code = -9


class _Pods:
    def __init__(self, *names):
        self.names = list(names)
        self.spawned = []

    def ready(self):
        return list(self.names)

    def spawn(self, pod):
        proc = _Proc(pod)
        self.spawned.append(proc)
        return proc


class PodForwardTest(unittest.TestCase):
    def _forward(self, pods):
        return api_forward.PodForward(pods.ready, pods.spawn, watch=False)

    def test_the_first_check_forwards_to_a_ready_pod(self):
        pods = _Pods("old-a", "old-b")
        forward = self._forward(pods)
        self.assertEqual(forward.check(), "old-a")
        self.assertEqual(forward.check(), "old-a")
        self.assertEqual(len(pods.spawned), 1)

    def test_a_new_forward_when_the_pod_goes(self):
        pods = _Pods("old-a", "old-b")
        forward = self._forward(pods)
        forward.check()
        pods.names = ["new-a", "old-b"]  # the roll replaced old-a
        self.assertEqual(forward.check(), "new-a")
        self.assertEqual(pods.spawned[0].code, -15, "the old forward is stopped")
        self.assertEqual(len(pods.spawned), 2)

    def test_a_new_forward_when_kubectl_ended(self):
        pods = _Pods("old-a")
        forward = self._forward(pods)
        forward.check()
        pods.spawned[0].code = 1
        self.assertEqual(forward.check(), "old-a")
        self.assertEqual(len(pods.spawned), 2)

    def test_restart_moves_to_another_pod_when_there_is_one(self):
        pods = _Pods("old-a", "new-b")
        forward = self._forward(pods)
        forward.check()
        self.assertEqual(forward.restart(), "new-b")
        pods.names = ["old-a"]
        self.assertEqual(forward.restart(), "old-a")

    def test_no_ready_pod_means_no_forward_until_one_is_ready(self):
        pods = _Pods()
        forward = self._forward(pods)
        self.assertIsNone(forward.check())
        pods.names = ["new-a"]
        self.assertEqual(forward.check(), "new-a")

    def test_close_stops_the_forward(self):
        pods = _Pods("old-a")
        forward = self._forward(pods)
        forward.check()
        forward.close()
        self.assertEqual(pods.spawned[0].code, -15)


class WorldApiTest(unittest.TestCase):
    """UpgradeWorld.api: the retry and the new forward, around the world's call."""

    def _world(self):
        world = UpgradeWorld.__new__(UpgradeWorld)
        world.api_retries = []
        world.forward = mock.Mock()
        return world

    def test_a_dropped_call_gets_a_new_forward_and_an_answer(self):
        world = self._world()
        answers = [http.client.RemoteDisconnected("closed"), (200, {"status": "Running"})]
        with mock.patch.object(PublishWorld, "api", side_effect=answers), \
                mock.patch.object(api_forward.time, "sleep"):
            self.assertEqual(world.api("GET", "/v1/x", key="k"), (200, {"status": "Running"}))
        world.forward.restart.assert_called_once()
        self.assertEqual(len(world.api_retries), 1)

    def test_a_server_answer_goes_back_as_it_is(self):
        world = self._world()
        with mock.patch.object(PublishWorld, "api", return_value=(503, "not ready")):
            self.assertEqual(world.api("GET", "/v1/x", key="k"), (503, "not ready"))
        world.forward.restart.assert_not_called()


if __name__ == "__main__":
    unittest.main()
