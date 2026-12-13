"""Unit tests of `scripts/check_dead_code_allows.py` (CLOACINA-T-1461).

    python3 -I scripts/tests/test_check_dead_code_allows.py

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

import check_dead_code_allows as check  # noqa: E402

LIB = "crates/a/src/lib.rs"


class DeadCodeAllows(unittest.TestCase):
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

    def test_no_allows_passes(self) -> None:
        self.write(LIB, "pub fn f() {}\n")
        self.assertEqual(self.run_check()[0], 0)

    def test_module_allow_fails_with_a_reason(self) -> None:
        self.write(LIB, "// A reason.\n#![allow(dead_code)]\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"{LIB}:2: module", out)

    def test_module_allow_in_a_list_fails(self) -> None:
        self.write(LIB, "#![allow(unused, dead_code)]\n")
        self.assertEqual(self.run_check()[0], 1)

    def test_bare_item_allow_fails(self) -> None:
        self.write(LIB, "#[allow(dead_code)]\nfn f() {}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"{LIB}: 1 bare (allowed 0)", out)
        self.assertIn(f"{LIB}:1: bare", out)

    def test_cfg_attr_allow_counts(self) -> None:
        self.write(LIB, "#[cfg_attr(test, allow(dead_code))]\nfn f() {}\n")
        self.assertEqual(self.run_check()[0], 1)

    def test_reason_on_the_same_line_passes(self) -> None:
        self.write(LIB, "#[allow(dead_code)] // Read only by serde.\n")
        self.assertEqual(self.run_check()[0], 0)

    def test_reason_on_the_line_above_passes(self) -> None:
        self.write(LIB, "    // Generated for the user's crate.\n"
                        "    #[allow(dead_code)]\n    fn f() {}\n")
        self.assertEqual(self.run_check()[0], 0)

    def test_doc_comment_and_empty_comment_are_not_reasons(self) -> None:
        self.write(LIB, "/// Docs.\n#[allow(dead_code)]\nfn f() {}\n"
                        "//\n#[allow(dead_code)]\nfn g() {}\n"
                        "#[allow(dead_code)] ///\nfn h() {}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"{LIB}: 3 bare (allowed 0)", out)

    def test_reason_two_lines_above_is_not_a_reason(self) -> None:
        self.write(LIB, "// A reason.\n#[cfg(test)]\n#[allow(dead_code)]\n")
        self.assertEqual(self.run_check()[0], 1)

    def test_allowed_counts_pass(self) -> None:
        self.write(LIB, "#![allow(dead_code)]\n#[allow(dead_code)]\nfn f() {}\n")
        self.assertEqual(self.run_check("--update")[0], 0)
        self.assertEqual(check.read_allowlist(self.root),
                         {LIB: {"module": 1, "bare": 1}})
        self.assertEqual(self.run_check()[0], 0)

    def test_one_more_in_an_allowed_file_fails(self) -> None:
        self.write(LIB, "#[allow(dead_code)]\nfn f() {}\n")
        self.run_check("--update")
        self.write(LIB, "#[allow(dead_code)]\nfn f() {}\n"
                        "#[allow(dead_code)]\nfn g() {}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"{LIB}: 2 bare (allowed 1)", out)

    def test_a_bare_allow_does_not_pay_for_a_module_allow(self) -> None:
        self.write(LIB, "#[allow(dead_code)]\nfn f() {}\n")
        self.run_check("--update")
        self.write(LIB, "#![allow(dead_code)]\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"{LIB}: 1 module (allowed 0)", out)

    def test_fewer_pass_and_ask_for_an_update(self) -> None:
        self.write(LIB, "#[allow(dead_code)]\nfn f() {}\n")
        self.run_check("--update")
        self.write(LIB, "fn f() {}\n")
        code, out = self.run_check()
        self.assertEqual(code, 0)
        self.assertIn("--update", out)

    def test_other_folders_files_and_ignored_files_are_not_read(self) -> None:
        self.write("examples/x/src/lib.rs", "#![allow(dead_code)]\n")
        self.write("crates/a/README.md", "#![allow(dead_code)]\n")
        self.write(".gitignore", "target/\n")
        self.write("crates/a/target/gen.rs", "#![allow(dead_code)]\n")
        self.assertEqual(self.run_check()[0], 0)


if __name__ == "__main__":
    unittest.main()
