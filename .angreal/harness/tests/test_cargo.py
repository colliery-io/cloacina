"""Tests of harness/cargo.py: the commands and the `target/` folder."""

import errno
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from harness.cargo import (
    DEFAULT_TIMEOUT_MINUTES,
    EMBEDDED_RUNNER_TESTS,
    TIMEOUT_PREFIX,
    core_test_commands,
    is_timeout,
    run_cargo_command,
    sweep_target,
)
from harness.paths import REPO_ROOT


class RunCargoCommand(unittest.TestCase):
    def test_default_limit_is_more_than_five_minutes(self):
        self.assertGreater(DEFAULT_TIMEOUT_MINUTES, 5)

    def test_command_that_finishes(self):
        ok, _out, err = run_cargo_command(
            Path("."), ["0"], timeout_minutes=1, program="sleep"
        )
        self.assertTrue(ok)
        self.assertFalse(is_timeout([err]))

    def test_command_past_the_limit_is_a_timeout(self):
        ok, _out, err = run_cargo_command(
            Path("."), ["5"], timeout_minutes=0.01, program="sleep"
        )
        self.assertFalse(ok)
        self.assertTrue(err.startswith(TIMEOUT_PREFIX))
        self.assertTrue(is_timeout([err]))

    def test_failure_is_not_a_timeout(self):
        ok, _out, err = run_cargo_command(
            Path("."), [], timeout_minutes=1, program="false"
        )
        self.assertFalse(ok)
        self.assertFalse(is_timeout([err]))


class CoreTestCommands(unittest.TestCase):
    FEATURES = ["--no-default-features", "--features", "sqlite,macros"]

    def test_sqlite_runs_the_embedded_runner_tests(self):
        # CLOACINA-T-1658: only a CI step ran these two test programs.
        integration, embedded = core_test_commands("sqlite", self.FEATURES)
        self.assertEqual(
            integration,
            ["cargo", "test", "-p", "cloacina", "--test", "integration"] + self.FEATURES
            + ["--", "--test-threads=1", "--nocapture", "sqlite"],
        )
        self.assertEqual(
            embedded,
            ["cargo", "test", "-p", "cloacina"] + self.FEATURES
            + ["--test", "sqlite_runner_restart", "--test", "trigger_cursor_embedded"]
            + ["--test", "sqlite_many_package_versions"],
        )

    def test_postgres_runs_the_integration_tests_only(self):
        commands = core_test_commands("postgres", ["--features", "postgres,sqlite,macros"])
        self.assertEqual(len(commands), 1)
        self.assertEqual(commands[0][-4:], ["--test-threads=1", "--nocapture", "--skip", "sqlite"])

    def test_the_filter_goes_to_each_command(self):
        integration, embedded = core_test_commands("sqlite", self.FEATURES, "cursor")
        self.assertEqual(integration[-1], "cursor")
        self.assertEqual(embedded[-2:], ["--", "cursor"])

    def test_each_embedded_runner_test_is_a_file_of_the_crate(self):
        tests = REPO_ROOT / "crates" / "cloacina" / "tests"
        for name in EMBEDDED_RUNNER_TESTS:
            self.assertTrue((tests / f"{name}.rs").is_file(), name)


class SweepTarget(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.project = Path(self._tmp.name)
        out = self.project / "target" / "debug" / "build" / "out"
        out.mkdir(parents=True)
        (out / "lib.rlib").write_bytes(b"x" * 100)

    def tearDown(self):
        self._tmp.cleanup()

    def test_no_target(self):
        shutil.rmtree(self.project / "target")
        self.assertEqual(sweep_target(self.project), (0, None))

    def test_removes_target(self):
        freed, warning = sweep_target(self.project)
        self.assertEqual(freed, 100)
        self.assertIsNone(warning)
        self.assertFalse((self.project / "target").exists())

    def test_folder_not_empty_on_first_removal(self):
        not_empty = OSError(errno.ENOTEMPTY, "Directory not empty")
        with mock.patch(
            "harness.cargo.shutil.rmtree", side_effect=[not_empty, None]
        ) as rmtree:
            freed, warning = sweep_target(self.project, delay_s=0)
        self.assertEqual(rmtree.call_count, 2)
        self.assertEqual(freed, 100)
        self.assertIsNone(warning)

    def test_removal_that_always_fails_gives_a_warning(self):
        not_empty = OSError(errno.ENOTEMPTY, "Directory not empty")
        with mock.patch("harness.cargo.shutil.rmtree", side_effect=not_empty) as rmtree:
            freed, warning = sweep_target(self.project, attempts=3, delay_s=0)
        self.assertEqual(rmtree.call_count, 3)
        self.assertEqual(freed, 0)
        self.assertIn("Directory not empty", warning)


if __name__ == "__main__":
    unittest.main()
