"""Unit tests of `scripts/check_install_address.py` (CLOACINA-T-1601).

    python3 -I scripts/tests/test_check_install_address.py

Standard library only. No test uses the network: each one gives the check a
function in place of the fetch.
"""

from __future__ import annotations

import contextlib
import io
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_install_address as check  # noqa: E402

SCRIPT = '#!/usr/bin/env bash\nBINARY="cloacinactl"\n'
# Made from two parts, so that the check does not find it in this file.
DEAD = "https://get.example.invalid/" + "install.sh"


def answers(url: str) -> str:
    return SCRIPT


def no_answer(url: str) -> str:
    raise OSError("Could not resolve host")


class InstallAddress(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.write("README.md", f"curl -fsSL {check.ADDRESS} | bash\n")

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def run_check(self, get=answers) -> tuple[int, str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main(root=self.root, get=get)
        return code, out.getvalue()

    def test_passes_when_the_address_answers(self) -> None:
        code, out = self.run_check()
        self.assertEqual(code, 0, out)

    def test_fails_when_the_address_does_not_answer(self) -> None:
        code, out = self.run_check(get=no_answer)
        self.assertEqual(code, 1)
        self.assertIn("does not answer", out)

    def test_fails_when_the_answer_is_not_the_script(self) -> None:
        code, out = self.run_check(get=lambda url: "<html>parked domain</html>")
        self.assertEqual(code, 1)
        self.assertIn("not with the install script", out)

    def test_fails_on_another_address_in_a_docs_page(self) -> None:
        self.write("docs/src/content/docs/how-to/install.md",
                   f"```sh\ncurl -fsSL {DEAD} | bash\n```\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn(f"docs/src/content/docs/how-to/install.md:2: {DEAD}", out)

    def test_fails_when_no_file_gives_the_address(self) -> None:
        self.write("README.md", "no install command\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("no file gives the install address", out)

    def test_the_files_of_the_repository_give_only_the_address(self) -> None:
        found = check.addresses(check.ROOT)
        self.assertTrue(found)
        self.assertEqual({url for _, _, url in found}, {check.ADDRESS})


if __name__ == "__main__":
    unittest.main()
