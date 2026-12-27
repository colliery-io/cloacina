"""Unit tests of the baseline compare of `.angreal/docs/ste_check.py`
(CLOACINA-T-1622).

    python3 -I scripts/tests/test_ste_check.py

Standard library only.
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(HERE)), ".angreal", "docs"))

import ste_check as check  # noqa: E402

FINDING = (1, "STE-S1", "a long sentence")


class Compare(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.baseline = self.root / "baseline.json"
        self.old_root = check.ROOT
        check.ROOT = self.root

    def tearDown(self) -> None:
        check.ROOT = self.old_root
        self.tmp.cleanup()

    def compare(self, baseline: dict, counts: dict) -> tuple[bool, str]:
        self.baseline.write_text(json.dumps(baseline))
        results = {rel: [FINDING] * n for rel, n in counts.items()}
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            ok = check.compare("source files", self.baseline, results)
        return ok, out.getvalue()

    def test_passes_when_each_count_is_the_baseline(self) -> None:
        ok, out = self.compare({"a.rs": 2}, {"a.rs": 2, "clean.rs": 0})
        self.assertTrue(ok, out)

    def test_fails_when_a_file_has_more_findings(self) -> None:
        ok, out = self.compare({"a.rs": 2}, {"a.rs": 3})
        self.assertFalse(ok)
        self.assertIn("a.rs: 3 findings, baseline 2", out)
        self.assertIn("more STE findings", out)

    def test_fails_when_a_file_is_not_in_the_baseline(self) -> None:
        ok, out = self.compare({}, {"new.rs": 1})
        self.assertFalse(ok)
        self.assertIn("new.rs: 1 findings, baseline 0", out)

    def test_fails_when_a_baseline_is_too_high(self) -> None:
        ok, out = self.compare({"a.rs": 18}, {"a.rs": 17})
        self.assertFalse(ok)
        self.assertIn("a.rs: 17 findings, baseline 18", out)
        self.assertIn("fewer STE findings", out)
        self.assertIn("--update", out)

    def test_fails_when_the_baseline_has_a_file_with_no_findings(self) -> None:
        ok, out = self.compare({"a.rs": 2, "gone.rs": 1}, {"a.rs": 2})
        self.assertFalse(ok)
        self.assertIn("gone.rs: 0 findings, baseline 1", out)


class Repository(unittest.TestCase):
    def test_the_baselines_of_the_repository_are_equal_to_the_findings(self) -> None:
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            code = check.main([])
        self.assertEqual(code, 0, out.getvalue())


if __name__ == "__main__":
    unittest.main()
