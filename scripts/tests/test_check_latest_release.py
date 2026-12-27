"""Unit tests of `scripts/check_latest_release.py` (CLOACINA-T-1615).

    python3 -I scripts/tests/test_check_latest_release.py

Standard library only. No test uses the network: each one gives the check a
function in place of the read of GitHub.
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

import check_latest_release as check  # noqa: E402

GOOD = '''\
      - name: Wave release notes
        run: |
          gh release create "${GITHUB_REF#refs/tags/}" \\
            --title "Provider wave ${WAVE}" \\
            --notes-file /tmp/wave-notes.md \\
            --latest=false \\
            || echo "release may already exist"
'''
BAD = GOOD.replace("            --latest=false \\\n", "")


def core() -> str:
    return "v0.15.0"


def wave() -> str:
    return "providers-v2026.12.1"


def no_answer() -> str:
    raise OSError("Could not resolve host")


class LatestRelease(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.write(GOOD)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, text: str) -> None:
        file = self.root / check.WORKFLOW
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def run_check(self, *argv: str, get=core) -> tuple[int, str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main(list(argv), root=self.root, get=get)
        return code, out.getvalue()

    def test_passes_when_the_wave_release_is_not_latest(self) -> None:
        code, out = self.run_check()
        self.assertEqual(code, 0, out)

    def test_fails_when_the_wave_release_has_no_flag(self) -> None:
        self.write(BAD)
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("provider_release.yml:3: `gh release create` has no --latest=false", out)

    def test_fails_when_the_workflow_has_no_release_command(self) -> None:
        self.write("jobs: {}\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("no `gh release create` command", out)

    def test_does_not_read_github_with_no_live_flag(self) -> None:
        code, out = self.run_check(get=no_answer)
        self.assertEqual(code, 0, out)

    def test_live_passes_when_the_latest_release_is_a_core_release(self) -> None:
        code, out = self.run_check("--live")
        self.assertEqual(code, 0, out)
        self.assertIn("the latest release is v0.15.0", out)

    def test_live_fails_when_the_latest_release_is_a_provider_wave(self) -> None:
        code, out = self.run_check("--live", get=wave)
        self.assertEqual(code, 1)
        self.assertIn("is providers-v2026.12.1, not a vX.Y.Z release", out)
        self.assertIn("gh release edit", out)

    def test_live_fails_on_a_tag_that_only_starts_like_a_core_release(self) -> None:
        code, out = self.run_check("--live", get=lambda: "v0.16.0-rc.1")
        self.assertEqual(code, 1)

    def test_live_fails_when_github_does_not_answer(self) -> None:
        code, out = self.run_check("--live", get=no_answer)
        self.assertEqual(code, 1)
        self.assertIn("could not read the latest release", out)

    def test_the_workflow_of_the_repository_has_the_flag(self) -> None:
        text = (check.ROOT / check.WORKFLOW).read_text()
        commands = check.create_commands(text)
        self.assertTrue(commands)
        for _, command in commands:
            self.assertIn(check.NOT_LATEST, command.split())


if __name__ == "__main__":
    unittest.main()
