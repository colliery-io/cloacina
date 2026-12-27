"""Unit tests of `scripts/check_test_files_run.py` (CLOACINA-T-1658).

    python3 -I scripts/tests/test_check_test_files_run.py

Standard library only, and no network.
"""

from __future__ import annotations

import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_test_files_run as check

RUNNER = ".angreal/test/bdd/suite/tests/run.py"


def workflow(*lines: str) -> dict[str, str]:
    return {"ci.yml": "jobs:\n  quick:\n    steps:\n" + "".join(f"{line}\n" for line in lines)}


class TestFilesRun(unittest.TestCase):
    def test_a_file_that_a_step_names_is_run(self) -> None:
        files = ["scripts/tests/test_a.py", ".angreal/test_b.py"]
        steps = workflow("      - run: |",
                         "          python3 -I scripts/tests/test_a.py",
                         "          python3 -I .angreal/test_b.py")
        self.assertEqual(check.not_run(files, steps), [])

    def test_a_file_that_no_step_names_is_not_run(self) -> None:
        # The fault of CLOACINA-T-1658.
        files = [".angreal/test_cargo_steps.py", "scripts/tests/test_a.py"]
        steps = workflow("      - run: python3 -I scripts/tests/test_a.py")
        self.assertEqual(check.not_run(files, steps), [".angreal/test_cargo_steps.py"])

    def test_each_runner_runs_its_own_folder(self) -> None:
        files = [".angreal/harness/tests/test_cargo.py",
                 ".angreal/test/bdd/suite/tests/test_rules.py"]
        steps = workflow("      - run: python3 -I .angreal/harness/tests/run.py")
        self.assertEqual(check.not_run(files, steps),
                         [".angreal/test/bdd/suite/tests/test_rules.py"])

    def test_a_comment_is_not_a_step(self) -> None:
        files = ["scripts/tests/test_a.py"]
        steps = workflow("      # python3 -I scripts/tests/test_a.py runs at night",
                         "      - run: echo")
        self.assertEqual(check.not_run(files, steps), files)

    def test_a_longer_path_does_not_count(self) -> None:
        files = ["scripts/tests/test_a.py"]
        steps = workflow("      - run: python3 old/scripts/tests/test_a.py",
                         "      - run: python3 scripts/tests/test_a.py.bak")
        self.assertEqual(check.not_run(files, steps), files)

    def test_a_runner_runs_the_files_of_its_folder_only(self) -> None:
        files = [".angreal/test/bdd/suite/tests/test_rules.py",
                 ".angreal/test/bdd/test_other.py"]
        steps = workflow(f"      - run: python3 -I {RUNNER}")
        self.assertEqual(check.not_run(files, steps), [".angreal/test/bdd/test_other.py"])

    def test_a_runner_that_no_step_names_runs_nothing(self) -> None:
        files = [".angreal/test/bdd/suite/tests/test_rules.py"]
        self.assertEqual(check.not_run(files, workflow("      - run: echo")), files)

    def test_other_files_are_not_test_files(self) -> None:
        files = ["scripts/tests/fixtures/data.py", ".angreal/task_test.py",
                 "tests/python/test_scenario_01_basic_api.py", "scripts/tests/test_a.txt"]
        self.assertEqual(check.not_run(files, workflow("      - run: echo")), [])

    def test_each_runner_is_there_and_loads_the_files_of_its_folder(self) -> None:
        for runner, folder in check.RUNNERS.items():
            self.assertEqual(runner.rsplit("/", 1)[0] + "/", folder)
            text = (check.ROOT / runner).read_text()
            self.assertTrue(any(loads in text for loads in check.RUNNER_LOADS), runner)

    def test_each_test_file_of_the_repository_is_run(self) -> None:
        self.assertEqual(check.main(), 0)


if __name__ == "__main__":
    unittest.main()
