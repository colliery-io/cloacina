"""The chapter upgrade (CLOACINA-T-1046): the choice of the previous release,
the promise's rule on rolling upgrades, the pins, and how the checks read what
the upgrade recorded. No server, no cluster."""

from __future__ import annotations

import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
BDD = os.path.dirname(os.path.dirname(HERE))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(BDD)))

# The folder that holds the `bdd` package.
sys.path.insert(0, os.path.dirname(BDD))

from bdd import chapters, gherkin, upgrade_plan  # noqa: E402
from bdd import upgrade_steps as chapter  # noqa: E402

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
        folder = os.path.join(ROOT, "crates", "cloacina", "src", "database", "migrations", "postgres")
        newest = upgrade_plan.newest_migration(os.listdir(folder))
        self.assertTrue(newest.isdigit())
        self.assertEqual(upgrade_plan.newest_migration(["001_a", "089_b", "010_c", "README"]), "089")

    def test_the_cli_asset_names_of_the_release_workflow(self):
        self.assertEqual(upgrade_plan.cli_asset("v0.13.0", "Linux", "x86_64"),
                         "cloacinactl-v0.13.0-x86_64-unknown-linux-gnu.tar.gz")
        self.assertEqual(upgrade_plan.cli_asset("v0.13.0", "Darwin", "arm64"),
                         "cloacinactl-v0.13.0-aarch64-apple-darwin.tar.gz")
        path = os.path.join(ROOT, ".github", "workflows", "unified_release.yml")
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


if __name__ == "__main__":
    unittest.main()
