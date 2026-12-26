"""Tests of cargo_steps.py.

    python3 -I .angreal/test_cargo_steps.py

Standard library only. Quick Checks of ci.yml runs it (CLOACINA-T-1658).
"""

import errno
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

from cargo_steps import (
    DEFAULT_TIMEOUT_MINUTES,
    TIMEOUT_PREFIX,
    is_timeout,
    run_cargo_command,
    sweep_target,
)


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
            "cargo_steps.shutil.rmtree", side_effect=[not_empty, None]
        ) as rmtree:
            freed, warning = sweep_target(self.project, delay_s=0)
        self.assertEqual(rmtree.call_count, 2)
        self.assertEqual(freed, 100)
        self.assertIsNone(warning)

    def test_removal_that_always_fails_gives_a_warning(self):
        not_empty = OSError(errno.ENOTEMPTY, "Directory not empty")
        with mock.patch("cargo_steps.shutil.rmtree", side_effect=not_empty) as rmtree:
            freed, warning = sweep_target(self.project, attempts=3, delay_s=0)
        self.assertEqual(rmtree.call_count, 3)
        self.assertEqual(freed, 0)
        self.assertIn("Directory not empty", warning)


if __name__ == "__main__":
    unittest.main()
