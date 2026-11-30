"""Unit tests of `scripts/check_sdk_versions.py` (CLOACINA-T-1244).

    python3 -I scripts/tests/test_check_sdk_versions.py

Standard library only. Each test copies the files the check reads into a
temporary folder, changes one version there, and runs the check on that copy.
"""

from __future__ import annotations

import contextlib
import io
import os
import re
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPTS = os.path.dirname(HERE)
ROOT = os.path.dirname(SCRIPTS)
sys.path.insert(0, SCRIPTS)

import check_sdk_versions as check  # noqa: E402

FILES = [
    "Cargo.toml",
    "clients/typescript/package.json",
    "ui/package.json",
    "ui/harness/package.json",
    "ui/Cargo.toml",
    "clients/python/pyproject.toml",
    "clients/python/src/cloacina_client/__init__.py",
    "docs/public/openapi.json",
]

PACKAGE_VERSION = re.compile(r'(\[package\][^\[]*?\nversion\s*=\s*")([^"]+)(")', re.DOTALL)


class CheckSdkVersions(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="sdk-versions-test-"))
        for rel in FILES:
            dest = self.tmp / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(os.path.join(ROOT, rel), dest)
        self.saved_root = check.ROOT
        check.ROOT = self.tmp

    def tearDown(self):
        check.ROOT = self.saved_root
        shutil.rmtree(self.tmp)

    def run_check(self) -> tuple[int, str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main()
        return code, out.getvalue()

    def test_the_repository_versions_agree(self):
        code, out = self.run_check()
        self.assertEqual(code, 0, out)

    def test_a_stale_ui_crate_version_fails(self):
        path = self.tmp / "ui/Cargo.toml"
        text = path.read_text()
        stale, count = PACKAGE_VERSION.subn(r"\g<1>0.0.1\g<3>", text, count=1)
        self.assertEqual(count, 1, "ui/Cargo.toml has no [package] version")
        path.write_text(stale)
        code, out = self.run_check()
        self.assertEqual(code, 1, out)
        self.assertIn("ui/Cargo.toml: 0.0.1", out)


if __name__ == "__main__":
    unittest.main()
