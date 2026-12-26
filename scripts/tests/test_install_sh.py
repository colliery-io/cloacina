"""Tests of `scripts/install.sh` (CLOACINA-T-1601).

    python3 -I scripts/tests/test_install_sh.py

Standard library only, and no network: a `curl` made by the test is first on
PATH. It answers the release list of GitHub and the two files of a release
from a folder of the test.
"""

from __future__ import annotations

import hashlib
import os
import stat
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "install.sh"
REPO = "example/cloacina"

# `curl -fsSL URL [-o FILE]`: the file of the URL in $FAKE_ROOT, or exit 22.
FAKE_CURL = r"""#!/usr/bin/env bash
url=""; out=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done
echo "$url" >> "$FAKE_ROOT/requests"
file="$FAKE_ROOT/$(printf '%s' "$url" | sed 's#^https://##; s#[?&=]#_#g')"
[ -f "$file" ] || exit 22
if [ -n "$out" ]; then cp "$file" "$out"; else cat "$file"; fi
"""


def release_list(*tags: str) -> str:
    """The release list of the GitHub API: one field on each line."""
    items = ",\n".join(
        f'  {{\n    "tag_name": "{tag}",\n    "draft": false\n  }}' for tag in tags)
    return f"[\n{items}\n]\n"


class InstallScript(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.web = self.root / "web"
        self.bin = self.root / "fakebin"
        self.bin.mkdir()
        curl = self.bin / "curl"
        curl.write_text(FAKE_CURL)
        curl.chmod(curl.stat().st_mode | stat.S_IXUSR)
        uname = subprocess.run(["uname", "-sm"], check=True, capture_output=True,
                               text=True).stdout.split()
        system = {"Linux": "unknown-linux-gnu", "Darwin": "apple-darwin"}[uname[0]]
        machine = {"x86_64": "x86_64", "amd64": "x86_64",
                   "arm64": "aarch64", "aarch64": "aarch64"}[uname[1]]
        self.target = f"{machine}-{system}"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def serve(self, path: str, data: bytes) -> None:
        file = self.web / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(data)

    def serve_release(self, tag: str) -> None:
        """A release with an archive of a `cloacinactl` that prints its tag."""
        binary = self.root / "cloacinactl"
        binary.write_text(f"#!/bin/sh\necho {tag}\n")
        binary.chmod(0o755)
        asset = f"cloacinactl-{tag}-{self.target}.tar.gz"
        archive = self.root / asset
        with tarfile.open(archive, "w:gz") as tar:
            tar.add(binary, arcname="cloacinactl")
        data = archive.read_bytes()
        base = f"github.com/{REPO}/releases/download/{tag}"
        self.serve(f"{base}/{asset}", data)
        self.serve(f"{base}/{asset}.sha256",
                   f"{hashlib.sha256(data).hexdigest()}  {asset}\n".encode())

    def serve_list(self, *tags: str) -> None:
        text = release_list(*tags).encode()
        self.serve(f"api.github.com/repos/{REPO}/releases_per_page_100", text)
        # What GitHub marks as the latest release: the first of the list.
        self.serve(f"api.github.com/repos/{REPO}/releases/latest",
                   release_list(tags[0]).encode())

    def install(self, *args: str) -> subprocess.CompletedProcess:
        env = dict(os.environ, CLOACINA_REPO=REPO, FAKE_ROOT=str(self.web),
                   PATH=f"{self.bin}{os.pathsep}{os.environ['PATH']}")
        return subprocess.run(
            ["bash", str(SCRIPT), "--prefix", str(self.root / "prefix"), *args],
            env=env, capture_output=True, text=True)

    def installed(self) -> str:
        binary = self.root / "prefix" / "bin" / "cloacinactl"
        return subprocess.run([str(binary)], check=True, capture_output=True,
                              text=True).stdout.strip()

    def test_takes_the_highest_core_release_not_a_provider_wave(self) -> None:
        self.serve_list("providers-v2026.12.1", "v0.9.0", "v0.15.0", "v0.14.2",
                        "v0.16.0-rc.1")
        self.serve_release("v0.15.0")
        done = self.install()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.installed(), "v0.15.0")

    def test_version_option_takes_that_release(self) -> None:
        self.serve_list("v0.15.0")
        self.serve_release("v0.14.0")
        done = self.install("--version", "0.14.0")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.installed(), "v0.14.0")

    def test_fails_when_the_checksum_is_wrong(self) -> None:
        self.serve_list("v0.15.0")
        self.serve_release("v0.15.0")
        asset = f"cloacinactl-v0.15.0-{self.target}.tar.gz"
        self.serve(f"github.com/{REPO}/releases/download/v0.15.0/{asset}.sha256",
                   b"0000  x\n")
        done = self.install()
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("SHA256 mismatch", done.stderr)

    def test_fails_when_there_is_no_core_release(self) -> None:
        self.serve_list("providers-v2026.12.1")
        done = self.install()
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("could not resolve latest release", done.stderr)


if __name__ == "__main__":
    unittest.main()
