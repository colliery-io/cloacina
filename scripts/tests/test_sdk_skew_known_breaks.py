"""Unit tests of `scripts/sdk_skew_known_breaks.py` (CLOACINA-T-1296).

    python3 -I scripts/tests/test_sdk_skew_known_breaks.py

Standard library only. Each test writes a small tree with the checks of the
known breaks into a temporary folder and runs the rewrite on it.
"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(HERE)
sys.path.insert(0, SCRIPTS)

import sdk_skew_known_breaks as breaks  # noqa: E402

ENTRY = {
    "clients": "0.12",
    "change": "a test change",
    "file": "tests/contract.py",
    "old": "    assert deleted.status == 'deleted'\n",
    "new": "    assert error.status == 404\n",
}
OTHER_CHECK = "    assert listed.total == 0\n"


class KnownBreaksTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "tests").mkdir()
        self.file = self.root / ENTRY["file"]
        self.file.write_text("def test():\n" + ENTRY["old"] + OTHER_CHECK)
        self.lines = []

    def tearDown(self):
        self.tmp.cleanup()

    def run_breaks(self, tag, entries=None):
        return breaks.apply(tag, self.root, breaks=entries or [ENTRY], out=self.lines.append)

    def test_the_check_is_rewritten_for_the_clients_of_its_minor(self):
        self.assertEqual(self.run_breaks("v0.12.0"), [])
        text = self.file.read_text()
        self.assertIn(ENTRY["new"], text)
        self.assertNotIn(ENTRY["old"], text)
        self.assertIn(OTHER_CHECK, text, "every other check stays")
        self.assertTrue(any("known break" in line for line in self.lines))

    def test_a_patch_release_of_the_same_minor_is_rewritten_too(self):
        self.assertEqual(self.run_breaks("v0.12.3"), [])
        self.assertIn(ENTRY["new"], self.file.read_text())

    def test_clients_of_a_later_minor_are_not_touched_and_the_entry_is_named_stale(self):
        self.assertEqual(self.run_breaks("v0.13.0"), [])
        self.assertIn(ENTRY["old"], self.file.read_text())
        self.assertTrue(any("remove it" in line for line in self.lines))

    def test_a_check_that_is_not_found_fails(self):
        self.file.write_text("def test():\n" + OTHER_CHECK)
        problems = self.run_breaks("v0.12.0")
        self.assertEqual(len(problems), 1)
        self.assertIn("0 times", problems[0])

    def test_a_check_found_twice_fails_and_is_not_rewritten(self):
        self.file.write_text("def test():\n" + ENTRY["old"] + ENTRY["old"])
        problems = self.run_breaks("v0.12.0")
        self.assertIn("2 times", problems[0])
        self.assertNotIn(ENTRY["new"], self.file.read_text())

    def test_a_missing_file_fails(self):
        self.file.unlink()
        self.assertIn("not in the previous release's tree", self.run_breaks("v0.12.0")[0])

    def test_versions(self):
        self.assertEqual(breaks.minor_of("v0.12.0"), "0.12")
        self.assertEqual(breaks.minor_of("1.4.2"), "1.4")
        with self.assertRaises(ValueError):
            breaks.minor_of("nightly")

    def test_each_listed_break_names_its_task_and_is_in_one_client_suite(self):
        for entry in breaks.KNOWN_BREAKS:
            self.assertIn("CLOACINA-T-", entry["change"])
            self.assertNotEqual(entry["old"], entry["new"])
            self.assertTrue(entry["file"].startswith(("crates/cloacina-client/", "clients/")))


if __name__ == "__main__":
    unittest.main()
