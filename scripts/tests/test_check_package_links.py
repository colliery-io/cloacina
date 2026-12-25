"""Unit tests of `scripts/check_package_links.py` (CLOACINA-T-1616).

    python3 -I scripts/tests/test_check_package_links.py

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

import check_package_links as check  # noqa: E402

LIVE = "https://docs.example.dev/cloacina/"
DEAD = "https://dead.example.dev/how-to/deploy"
# The domain of the dead links of release 0.15.0, in two parts so that a
# search of the repository does not find it here.
OLD_DOMAIN = "cloacina" + ".dev"


def answers(url: str) -> None:
    if url.startswith("https://dead."):
        raise OSError("Could not resolve host")


class PackageLinks(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.write("charts/app/Chart.yaml", f"name: app\nhome: {LIVE}\n")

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

    def test_passes_when_each_link_answers(self) -> None:
        code, out = self.run_check()
        self.assertEqual(code, 0, out)
        self.assertIn("OK 1 links", out)

    def test_fails_on_a_dead_link_in_each_kind_of_file(self) -> None:
        files = {
            "charts/app/Chart.yaml": f"home: {DEAD}\n",
            "charts/app/README.md": f"See [the guide]({DEAD}).\n",
            "charts/app/README.md.gotmpl": f"See [the guide]({DEAD}).\n",
            "charts/app/values.yaml": f"# See {DEAD}\n",
            "charts/app/templates/NOTES.txt": f"Docs: {DEAD}\n",
            "crates/cloacina-python/pyproject.toml": f'Documentation = "{DEAD}"\n',
            ".github/pypi-description.md": f"- [Tutorial]({DEAD})\n",
        }
        for path, text in files.items():
            self.write(path, text)
        code, out = self.run_check()
        self.assertEqual(code, 1)
        for path in files:
            self.assertIn(f"FAIL {path}:1: {DEAD} does not answer", out)

    def test_does_not_open_an_example_host(self) -> None:
        self.write("charts/app/values.yaml",
                   "url: https://alerts.example.com/hook\n"
                   "url: http://localhost:8080/v1/health\n"
                   "url: http://my-release-app:8080\n"
                   "url: https://logs.example.com/search?run={execution_id}\n")
        opened = []
        code, out = self.run_check(get=opened.append)
        self.assertEqual(code, 0, out)
        self.assertEqual(opened, [LIVE])

    def test_opens_a_link_one_time(self) -> None:
        self.write("charts/app/README.md", f"[a]({LIVE}) and [b]({LIVE}).\n")
        opened = []
        code, out = self.run_check(get=opened.append)
        self.assertEqual(code, 0, out)
        self.assertEqual(opened, [LIVE])

    def test_the_files_of_the_repository_have_no_link_to_the_old_domain(self) -> None:
        found = check.links(check.ROOT)
        self.assertTrue(found)
        old = [entry for entry in found if OLD_DOMAIN in entry[2]]
        self.assertEqual(old, [])


if __name__ == "__main__":
    unittest.main()
