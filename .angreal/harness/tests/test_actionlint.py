"""Tests of `harness.actionlint`: the pinned programs. No network."""

import hashlib
import io
import tarfile
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

from harness import actionlint

LINUX = ("Linux", "x86_64")


def _archive(member: str, content: bytes) -> bytes:
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as tar:
        info = tarfile.TarInfo(member)
        info.size = len(content)
        tar.addfile(info, io.BytesIO(content))
    return out.getvalue()


class Program(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name) / "tools"
        self.archive = _archive("actionlint", b"program")
        digest = hashlib.sha256(self.archive).hexdigest()
        self.tool = replace(actionlint.ACTIONLINT, files={LINUX: ("linux_amd64.tar.gz", digest)})

    def _program(self, get, machine=LINUX):
        with mock.patch("platform.system", return_value=machine[0]), \
                mock.patch("platform.machine", return_value=machine[1]):
            return actionlint.program(self.tool, self.folder, get)

    def test_the_first_run_downloads_and_the_next_one_does_not(self):
        urls = []

        def get(url):
            urls.append(url)
            return self.archive

        first = self._program(get)
        self.assertEqual(first.read_bytes(), b"program")
        self.assertTrue(first.stat().st_mode & 0o100)
        self.assertEqual(self._program(get), first)
        self.assertEqual(len(urls), 1)

    def test_an_archive_with_a_different_checksum_is_refused(self):
        with self.assertRaisesRegex(RuntimeError, "SHA-256"):
            self._program(lambda _: _archive("actionlint", b"changed"))
        self.assertFalse(self.folder.exists())

    def test_a_platform_with_no_pin_is_an_error(self):
        with self.assertRaisesRegex(RuntimeError, "no pinned file for Plan9 mips"):
            self._program(lambda _: self.archive, ("Plan9", "mips"))


if __name__ == "__main__":
    unittest.main()
