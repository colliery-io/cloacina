"""Unit tests of `scripts/check_old_codes.py` (CLOACINA-T-1460).

    python3 -I scripts/tests/test_check_old_codes.py

Standard library only. Each test makes a git folder in a temporary folder
and runs the check on it.
"""

from __future__ import annotations

import contextlib
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_old_codes as check

# Made from two parts, so that this file has no old code.
CODE = "CLOACI-" + "T-0001"
OTHER = "CLOACI-" + "I-0002"


class OldCodes(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        (self.root / "scripts").mkdir()

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def run_check(self, *argv: str) -> tuple[int, str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main(list(argv), root=self.root)
        return code, out.getvalue()

    def test_no_codes_passes(self) -> None:
        self.write("crates/a/src/lib.rs", "// CLOACINA-T-1460\n")
        self.assertEqual(self.run_check()[0], 0)

    def test_new_code_fails(self) -> None:
        self.write("crates/a/src/lib.rs", f"// {CODE}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"crates/a/src/lib.rs:1: {CODE}", out)

    def test_allowed_codes_pass(self) -> None:
        self.write("docs/page.md", f"{CODE} and {OTHER}\n")
        self.assertEqual(self.run_check("--update")[0], 0)
        self.assertEqual(check.read_allowlist(self.root), {"docs/page.md": 2})
        self.assertEqual(self.run_check()[0], 0)

    def test_one_more_code_in_an_allowed_file_fails(self) -> None:
        self.write("providers/p/CHANGELOG.md", f"{CODE}\n")
        self.run_check("--update")
        self.write("providers/p/CHANGELOG.md", f"{CODE}\n{OTHER}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("providers/p/CHANGELOG.md: 2 (allowed 1)", out)

    def test_fewer_codes_fail_and_ask_for_an_update(self) -> None:
        self.write(".angreal/task.py", f"{CODE} {OTHER}\n")
        self.run_check("--update")
        self.write(".angreal/task.py", f"{CODE}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(".angreal/task.py: 1 (allowed 2)", out)
        self.assertIn("--update", out)
        self.assertEqual(self.run_check("--update")[0], 0)
        self.assertEqual(self.run_check()[0], 0)

    def test_a_file_of_the_allow_list_with_no_code_fails(self) -> None:
        self.write("docs/page.md", f"{CODE}\n")
        self.run_check("--update")
        self.write("docs/page.md", "no code\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("docs/page.md: 0 (allowed 1)", out)

    def test_the_allow_list_of_the_repository_is_equal_to_the_files(self) -> None:
        self.assertEqual(check.count_codes(check.ROOT),
                         check.read_allowlist(check.ROOT))

    def test_other_folders_and_ignored_files_are_not_read(self) -> None:
        self.write("README.md", f"{CODE}\n")
        self.write(".gitignore", "target/\n")
        self.write("examples/x/target/out.txt", f"{CODE}\n")
        self.assertEqual(self.run_check()[0], 0)

    def test_only_t_i_a_s_codes_count(self) -> None:
        self.write("scripts/x.py", "CLOACI-X-0001 CLOACINA-T-0001\n")
        self.assertEqual(self.run_check()[0], 0)


if __name__ == "__main__":
    unittest.main()
