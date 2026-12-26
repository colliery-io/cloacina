"""Unit tests of `harness.scenarios`."""

import subprocess
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

from harness import scenarios

FILE = "test_scenario_01_basic_api.py"


class Scenarios(unittest.TestCase):
    def run_file(self, *answers, file=FILE):
        results = scenarios.ScenarioResults()
        with mock.patch.object(scenarios.subprocess, "run", side_effect=answers) as run, mock.patch("builtins.print"):
            ok = scenarios.run_pytest_scenarios(SimpleNamespace(path=Path("venv")), "memory", results, file=file)
        return ok, results, run.call_count

    def test_a_scenario_that_passes(self):
        ok, results, _ = self.run_file(mock.Mock(returncode=0, stdout="", stderr=""))
        self.assertTrue(ok)
        self.assertEqual(results.get_summary()["passed"], 1)

    def test_a_failure_is_not_tried_again(self):
        ok, results, calls = self.run_file(mock.Mock(returncode=1, stdout="FAILED x", stderr=""))
        self.assertFalse(ok)
        self.assertEqual(calls, 1)
        self.assertEqual(results.get_failed_results()[0].get_failure_summary(), "FAILED x")

    def test_a_crash_is_a_failure(self):
        self.assertFalse(self.run_file(mock.Mock(returncode=-11, stdout="", stderr=""))[0])

    def test_a_hang_is_tried_three_times_and_then_fails(self):
        hang = subprocess.TimeoutExpired("pytest", 180)
        ok, results, calls = self.run_file(hang, hang, hang)
        self.assertFalse(ok)
        self.assertEqual(calls, 3)
        self.assertEqual(results.results[0].return_code, 124)

    def test_a_file_that_is_not_there_fails(self):
        self.assertFalse(self.run_file(file="test_none.py")[0])

    def test_the_summary_of_pytest(self):
        result = scenarios.ScenarioResult(
            "f", "sqlite", False, stdout="x\n=== short test summary info ===\nFAILED a - b\n=== 1 failed ===\n"
        )
        self.assertEqual(result.get_short_failures(), "FAILED a - b")
