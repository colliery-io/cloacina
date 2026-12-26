"""Unit tests of `scripts/check_cloaca_extras.py` (CLOACINA-T-1647).

    python3 -I scripts/tests/test_check_cloaca_extras.py

Standard library only, and no network.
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

import check_cloaca_extras as check

NO_EXTRAS = '[project]\nname = "cloaca"\n\n[project.urls]\nHomepage = "https://example.invalid"\n'
ONE_EXTRA = NO_EXTRAS + '\n[project.optional-dependencies]\ndev_tools = ["pytest"]\n\n[tool.maturin]\n'


class CloacaExtras(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.names: list[str] = []
        self.write(check.MANIFEST, NO_EXTRAS)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
        if path not in self.names:
            self.names.append(path)

    def faults(self) -> list[str]:
        return check.faults(self.root, self.names)

    def test_passes_on_the_plain_install_line(self) -> None:
        self.write("examples/first.py", '"""\n    pip install cloaca\n"""\n')
        self.assertEqual(self.faults(), [])

    def test_fails_on_an_extra_that_the_manifest_does_not_declare(self) -> None:
        self.write("examples/first.py", '"""\n    pip install cloaca[sqlite]\n"""\n')
        self.assertEqual(self.faults(), [
            "examples/first.py:2: cloaca[sqlite] is not an extra of the package"])

    def test_fails_on_a_quoted_line_with_two_extras(self) -> None:
        self.write("docs/install.md", 'Run `pip install "cloaca[postgres, sqlite]"`.\n')
        self.assertEqual(len(self.faults()), 2)

    def test_passes_on_an_extra_that_the_manifest_declares(self) -> None:
        self.write(check.MANIFEST, ONE_EXTRA)
        self.write("docs/install.md", "pip install cloaca[dev-tools]\n")
        self.assertEqual(self.faults(), [])

    def test_fails_on_an_undeclared_extra_beside_a_declared_one(self) -> None:
        self.write(check.MANIFEST, ONE_EXTRA)
        self.write("docs/install.md", "pip install cloaca[dev_tools,sqlite]\n")
        self.assertEqual(self.faults(), [
            "docs/install.md:1: cloaca[sqlite] is not an extra of the package"])

    def test_does_not_read_the_changelog_or_the_archive(self) -> None:
        self.write("CHANGELOG.md", "- removed `cloaca[sqlite]`\n")
        self.write(".metis/old.md", "pip install cloaca[sqlite]\n")
        self.assertEqual(self.faults(), [])

    def test_passes_over_a_file_that_is_not_text(self) -> None:
        (self.root / "logo.png").write_bytes(b"\x89PNG\xff\xfe")
        self.names.append("logo.png")
        self.assertEqual(self.faults(), [])

    def test_the_repository_names_no_extra_that_does_not_exist(self) -> None:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main()
        self.assertEqual(code, 0, out.getvalue())


if __name__ == "__main__":
    unittest.main()
