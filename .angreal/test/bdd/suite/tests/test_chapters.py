"""The dry run of the chapters: every feature parsed, every step resolved.

The driver's chapter files import no angreal, so the same check that
`angreal test bdd standing --dry-run` prints can run here with the system
Python.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
BDD = os.path.dirname(os.path.dirname(HERE))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(BDD)))

# The folder that holds the `bdd` package.
sys.path.insert(0, os.path.dirname(BDD))

from bdd import chapters, gherkin


class DryRunTest(unittest.TestCase):
    def test_the_dry_run_of_this_checkout_passes(self):
        lines, problems = chapters.dry_run(ROOT)
        self.assertEqual(problems, [])
        text = "\n".join(lines)
        self.assertIn("chapter publishing", text)
        self.assertIn("chapter standing", text)
        self.assertIn("features/standing/standing_workload.feature: 5 scenarios", text)
        self.assertIn("no rule yet", text)

    def test_the_chapters_are_found_by_their_files(self):
        found = {chapter.name: chapter for chapter in chapters.discover()}
        self.assertEqual(sorted(found), ["capacity", "failure", "mysql", "operations", "providers",
                                         "providers_aws", "publishing", "reactors", "run_once",
                                         "schedules", "standing",
                                         "tenant_code", "tenants", "upgrade"])
        self.assertTrue(found["reactors"].has_rules)
        self.assertTrue(found["providers"].has_rules)
        self.assertTrue(found["mysql"].has_rules)
        self.assertEqual(found["standing"].steps_file, "standing_steps.py")
        self.assertTrue(found["standing"].has_rules)
        self.assertEqual(found["publishing"].features,
                         ("features/publishing/independent_publish.feature",))
        with self.assertRaises(gherkin.GherkinError):
            chapters.find("no-such-chapter")

    def test_each_scenario_of_the_workload_feature_ends_in_a_then(self):
        feature = chapters.load_features(chapters.find("standing"), ROOT)[0]
        self.assertEqual(len(feature.background), 2)
        for scenario in feature.scenarios:
            self.assertEqual(scenario.steps[-1].kind, "Then", scenario.name)
            self.assertFalse(scenario.is_gap, scenario.name)

    def test_a_step_with_no_definition_and_a_feature_nobody_owns_are_problems(self):
        with tempfile.TemporaryDirectory() as root:
            shutil.copytree(os.path.join(ROOT, "features"), os.path.join(root, "features"))
            shutil.copytree(os.path.join(ROOT, "examples", "fixtures"),
                            os.path.join(root, "examples", "fixtures"),
                            ignore=shutil.ignore_patterns("target", "*.rs", "Cargo.*"))
            feature = os.path.join(root, "features", "standing", "standing_workload.feature")
            with open(feature, "a", encoding="utf-8") as handle:
                handle.write("\n  Scenario: A step nobody wrote\n"
                             "    When a team does a thing with no definition\n"
                             "    Then nothing can be said about it\n")
            os.makedirs(os.path.join(root, "features", "orphan"))
            with open(os.path.join(root, "features", "orphan", "orphan.feature"), "w",
                      encoding="utf-8") as handle:
                handle.write("Feature: Nobody owns this\n\n  Scenario: One\n    Then it is unowned\n")
            _lines, problems = chapters.dry_run(root)
            text = "\n".join(problems)
            self.assertIn("no step definition for: When a team does a thing with no definition", text)
            self.assertIn("no step definition for: Then nothing can be said about it", text)
            self.assertIn("features/orphan/orphan.feature: no steps file names this feature", text)
            self.assertEqual(len(problems), 3, text)


FEATURE = """Feature: Outcomes

  Scenario: Passes
    Given it is set up
    Then it holds

  Scenario: Fails
    Given it is set up
    Then it does not hold

  Scenario: Too early
    Given it is old enough
    Then it holds

  Scenario: Fails, then too early
    Given it is set up
    Then it does not hold
    And it is judged later

  @gap @CLOACINA-T-1022
  Scenario: A gap, too early
    Given it is old enough
    Then it holds
"""


def _registry(ran):
    steps = gherkin.StepRegistry()

    @steps.given("it is set up")
    def set_up(world):
        ran.append("set up")

    @steps.given("it is old enough")
    def old_enough(world):
        raise gherkin.CannotJudge("too young: judged from the third day")

    @steps.then("it holds")
    def holds(world):
        ran.append("holds")

    @steps.then("it does not hold")
    def does_not_hold(world):
        raise AssertionError("it does not")

    @steps.then("it is judged later")
    def later(world):
        raise gherkin.CannotJudge("later")

    return steps


class CannotJudgeTest(unittest.TestCase):
    def run_feature(self, only=None):
        ran = []
        feature = gherkin.parse(FEATURE)
        results = gherkin.run(feature, _registry(ran), object(), only=only, log=lambda text: None)
        return feature, results, ran

    def test_a_step_that_cannot_judge_stops_the_scenario_and_has_its_own_outcome(self):
        _feature, results, ran = self.run_feature(only={3})
        result = results[0]
        self.assertEqual(result.outcome, gherkin.CANNOT_JUDGE)
        self.assertEqual(result.failures, [])
        self.assertEqual(str(result.cannot_judge[0]), "Given it is old enough")
        self.assertEqual([str(step) for step in result.skipped], ["Then it holds"])
        self.assertNotIn("holds", ran)

    def test_cannot_judge_does_not_fail_the_run(self):
        _feature, results, _ran = self.run_feature(only={1, 3, 5})
        self.assertEqual([r.outcome for r in results],
                         [gherkin.PASS, gherkin.CANNOT_JUDGE, gherkin.CANNOT_JUDGE])
        self.assertFalse(gherkin.run_failed(results))

    def test_a_failure_before_it_still_counts(self):
        _feature, results, _ran = self.run_feature(only={4})
        self.assertEqual(results[0].outcome, gherkin.NEW_FAILURE)
        self.assertTrue(gherkin.run_failed(results))

    def test_the_report_and_the_summary_count_it(self):
        feature, results, _ran = self.run_feature()
        text = gherkin.report(feature, results)
        self.assertIn("3. Too early\n   result: CANNOT JUDGE\n", text)
        self.assertIn("   cannot judge: Given it is old enough (line 12)\n"
                      "           too young: judged from the third day\n", text)
        self.assertIn("   note: the promise was not judged on this run.", text)
        self.assertIn("5. A gap, too early\n   result: CANNOT JUDGE (CLOACINA-T-1022)\n", text)
        self.assertNotIn("PASSED. The gap may be closed", text)
        self.assertIn("Summary: 1 pass, 0 known gap, 2 new failure, 0 unexpected pass, 2 cannot judge "
                      "(of 5 run, 5 in the feature)", text)
        self.assertTrue(gherkin.run_failed(results))

    def test_the_summary_of_a_run_with_none_says_zero(self):
        feature, results, _ran = self.run_feature(only={1})
        self.assertIn("Summary: 1 pass, 0 known gap, 0 new failure, 0 unexpected pass, 0 cannot judge "
                      "(of 1 run, 5 in the feature)", gherkin.report(feature, results))


if __name__ == "__main__":
    unittest.main()
