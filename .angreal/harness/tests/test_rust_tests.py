"""Tests of `harness.rust_tests`: each Rust test program has a command that runs it."""

import tempfile
import unittest
from pathlib import Path

from harness import rust_tests
from harness.paths import REPO_ROOT


def _run(command):
    return rust_tests.parse(command.split())


class Parse(unittest.TestCase):
    def test_a_command_with_no_target_runs_each_program(self):
        for command in ("cargo test -p a", "cargo test -p a --tests", "cargo test -p a --lib --tests -- --lib",
                        "cargo test --package a --all-targets --features x"):
            with self.subTest(command):
                self.assertTrue(_run(command).runs("a", "one"))
                self.assertFalse(_run(command).runs("b", "one"))

    def test_a_command_with_other_targets_runs_no_program(self):
        for command in ("cargo test -p a --lib", "cargo test -p a --doc", "cargo test -p a --bin a -- --tests"):
            with self.subTest(command):
                self.assertFalse(_run(command).runs("a", "one"))

    def test_a_named_program_can_be_a_pattern(self):
        command = _run("cargo test -p a --test *one* --test two")
        self.assertEqual([command.runs("a", name) for name in ("the_one_wasm", "two", "three")], [True, True, False])


class Commands(unittest.TestCase):
    def test_a_workflow(self):
        found = list(rust_tests.of_workflow(
            "      # cargo test -p a\n"
            "      - run: cargo test -p b --test '*x*'\n"
            "        run: |\n          cargo test \\\n            -p c --lib\n"
        ))
        self.assertEqual([(c.crates, c.programs) for c in found], [(("b",), ("*x*",)), (("c",), ())])

    def test_a_task_file(self):
        found = list(rust_tests.of_task_file('run(["cargo", "test", "-p", "a", "--test", "one", "--", name])\nrun(["cargo", "build"])\n'))
        self.assertEqual([(c.crates, c.programs) for c in found], [(("a",), ("one",))])


class Workspace(unittest.TestCase):
    def test_each_test_program_is_run_by_a_task_or_a_ci_step(self):
        # CLOACINA-T-1694: nothing ran the five programs of cloacina-server and cloacina-workflow.
        self.assertEqual(rust_tests.programs_that_nothing_runs(REPO_ROOT), [])
        # The check reads something: the crates of the matrix and the programs in folders.
        found = rust_tests.programs(REPO_ROOT)
        self.assertIn(("cloacina", "integration"), found)
        self.assertIn(("cloacina-python", "late_imports"), found)
        self.assertNotIn(("cloacina", "fixtures"), found)

    def test_a_new_program_that_nothing_runs_is_found(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            tests = root / "crates" / "cloacina" / "tests"
            tests.mkdir(parents=True)
            (tests / "fixtures.rs").write_text("")
            (tests / "sqlite_runner_restart.rs").write_text('#[path = "../fixtures.rs"]\nmod fixtures;\n')
            (tests / "new_program.rs").write_text("")
            self.assertEqual(
                rust_tests.programs_that_nothing_runs(root),
                ["crates/cloacina/tests: no task and no CI step runs the test program `new_program`"],
            )


if __name__ == "__main__":
    unittest.main()
