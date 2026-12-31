"""Tests of `.github/scripts/build-on-old-glibc.sh` (CLOACINA-T-1762).

    python3 -I scripts/tests/test_build_on_old_glibc.py

Standard library only. No container starts: a `docker` made by the test is
first on PATH and writes its arguments to a file.
"""

from __future__ import annotations

import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
SCRIPT = ROOT / ".github" / "scripts" / "build-on-old-glibc.sh"


class BuildTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.checkout = Path(tmp.name)
        self.toolchain_file = self.checkout / "rust-toolchain.toml"
        self.toolchain_file.write_text((ROOT / "rust-toolchain.toml").read_text())
        self.args = self.checkout / "docker-args"
        fakebin = self.checkout / "fakebin"
        fakebin.mkdir()
        for name, body in (("docker", f'printf "%s\\n" "$@" > "{self.args}"; exit "${{DOCKER_STATUS:-0}}"'),
                           ("sudo", "exit 0")):
            program = fakebin / name
            program.write_text(f"#!/usr/bin/env bash\n{body}\n")
            program.chmod(program.stat().st_mode | stat.S_IXUSR)
        self.path = f"{fakebin}{os.pathsep}{os.environ['PATH']}"

    def run_script(self, **env: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["bash", str(SCRIPT), "cargo", "build", "--release"], cwd=self.checkout, check=False,
            env={"PATH": self.path, "HOME": str(self.checkout), **env}, capture_output=True, text=True)

    def test_the_image_uses_the_toolchain_of_the_runner_and_installs_none(self) -> None:
        channel = re.search(r'^channel = "(.+)"$', self.toolchain_file.read_text(), re.MULTILINE)[1]
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        args = self.args.read_text().splitlines()
        self.assertIn(f"RUSTUP_TOOLCHAIN={channel}", args)
        self.assertIn("RUSTUP_AUTO_INSTALL=0", args)
        self.assertEqual(args[-3:], ["cargo", "build", "--release"])

    def test_a_toolchain_file_with_no_channel_stops_the_build(self) -> None:
        self.toolchain_file.write_text("[toolchain]\n")
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("rust-toolchain.toml has no channel", result.stderr)
        self.assertFalse(self.args.exists())

    def test_a_failed_build_fails_the_script(self) -> None:
        self.assertEqual(self.run_script(DOCKER_STATUS="7").returncode, 7)


if __name__ == "__main__":
    unittest.main()
