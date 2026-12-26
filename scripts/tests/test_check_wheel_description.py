"""Tests of `scripts/check_wheel_description.py` (CLOACINA-T-1628).

    python3 -I scripts/tests/test_check_wheel_description.py

Standard library only, and no network. The wheels and the source
distributions are made by the test.
"""

from __future__ import annotations

import contextlib
import io
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(SCRIPTS))

import check_package_links
import check_wheel_description as check

HEADERS = "Metadata-Version: 2.4\nName: cloaca\nVersion: 0.15.0\n"
MARKDOWN = "Description-Content-Type: text/markdown; charset=UTF-8\n"
MANIFEST = '[build-system]\nrequires = ["maturin"]\n\n[project]\nname = "cloaca"\n'


class CheckCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.package = self.root / check.PACKAGE
        self.package.mkdir(parents=True)

    def run_check(self, *arguments: str) -> tuple[int, str]:
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = check.main(list(arguments), root=self.root)
        return code, out.getvalue()


class ManifestTests(CheckCase):
    def manifest(self, text: str, crate: str = 'readme = "README.md"') -> None:
        (self.package / "pyproject.toml").write_text(text)
        (self.package / "Cargo.toml").write_text(
            f'[package]\nname = "cloacina-python"\n{crate}\n\n[lib]\nname = "x"\n')

    def test_passes_with_a_readme_of_absolute_links(self) -> None:
        self.manifest(MANIFEST + 'readme = "README.md"\n')
        (self.package / "README.md").write_text(
            "# Cloaca\n\n[Docs](https://docs.example.com/) and [Install](#install).\n")
        code, out = self.run_check()
        self.assertEqual(code, 0, out)

    def test_fails_when_the_project_table_names_no_readme(self) -> None:
        # A `readme` key of another table does not count.
        self.manifest(MANIFEST + '\n[tool.other]\nreadme = "README.md"\n')
        (self.package / "README.md").write_text("# Cloaca\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("names no readme", out)

    def test_fails_when_the_crate_names_a_different_readme(self) -> None:
        # The readme of the workspace, as in 0.15.0, and a different path.
        for crate in ("readme.workspace = true", 'readme = "../../README.md"', ""):
            self.manifest(MANIFEST + 'readme = "README.md"\n', crate)
            (self.package / "README.md").write_text("# Cloaca\n")
            code, out = self.run_check()
            self.assertEqual(code, 1, crate)
            self.assertIn('Cargo.toml: the [package] table does not name the readme '
                          'of pyproject.toml; write readme = "README.md"', out)

    def test_fails_when_the_readme_is_not_there_or_is_empty(self) -> None:
        self.manifest(MANIFEST + 'readme = "README.md"\n')
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("is not there", out)
        (self.package / "README.md").write_text("\n\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("is empty", out)

    def test_fails_on_a_relative_link_and_on_a_relative_image(self) -> None:
        self.manifest(MANIFEST + 'readme = "README.md"\n')
        (self.package / "README.md").write_text(
            "# Cloaca\n\nSee [LICENSE](LICENSE).\n\n![logo](docs/logo.png)\n")
        code, out = self.run_check()
        self.assertEqual(code, 1)
        self.assertIn("the link LICENSE is relative", out)
        self.assertIn("the link docs/logo.png is relative", out)

    def test_the_manifest_of_the_repository_passes(self) -> None:
        self.assertEqual(check.check_manifest(), [])

    def test_the_link_check_reads_the_readme_of_the_repository(self) -> None:
        """The links of the description are opened by `angreal docs package-links`."""
        manifest = (check.ROOT / check.PACKAGE / "pyproject.toml").read_text()
        self.assertIn(f"{check.PACKAGE}/{check.readme_name(manifest)}",
                      check_package_links.FILES)


class BuiltFileTests(CheckCase):
    def wheel(self, metadata: str, name: str = "cloaca-0.15.0-cp39-abi3-linux_x86_64.whl") -> Path:
        path = self.root / name
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("cloaca/__init__.py", "")
            archive.writestr("cloaca-0.15.0.dist-info/METADATA", metadata)
        return path

    def sdist(self, metadata: str) -> Path:
        path = self.root / "cloaca-0.15.0.tar.gz"
        with tarfile.open(path, "w:gz") as archive:
            for name, text in (("cloaca-0.15.0/crates/nested/PKG-INFO", HEADERS),
                               ("cloaca-0.15.0/PKG-INFO", metadata)):
                data = text.encode()
                info = tarfile.TarInfo(name)
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
        return path

    def test_a_wheel_and_an_sdist_with_a_description_pass(self) -> None:
        text = HEADERS + MARKDOWN + "\n# Cloaca\n\nThe Python package.\n"
        code, out = self.run_check(str(self.wheel(text)), str(self.sdist(text)))
        self.assertEqual(code, 0, out)
        self.assertIn("OK 2 built files", out)

    def test_a_wheel_with_no_description_fails(self) -> None:
        """The metadata of the 0.15.0 release: headers only."""
        code, out = self.run_check(str(self.wheel(HEADERS)))
        self.assertEqual(code, 1)
        self.assertIn(".whl: the description is empty", out)

    def test_an_sdist_with_no_description_fails(self) -> None:
        code, out = self.run_check(str(self.sdist(HEADERS + MARKDOWN + "\n\n")))
        self.assertEqual(code, 1)
        self.assertIn("cloaca-0.15.0.tar.gz: the description is empty", out)

    def test_a_description_that_is_not_markdown_fails(self) -> None:
        code, out = self.run_check(str(self.wheel(HEADERS + "\n# Cloaca\n")))
        self.assertEqual(code, 1)
        self.assertIn("Description-Content-Type is not set", out)

    def test_a_folder_is_read_and_an_empty_folder_fails(self) -> None:
        folder = self.root / "wheels"
        folder.mkdir()
        code, out = self.run_check(str(folder))
        self.assertEqual(code, 1)
        self.assertIn("no wheel and no source distribution", out)
        text = HEADERS + MARKDOWN + "\n# Cloaca\n"
        self.wheel(text).rename(folder / "cloaca-0.15.0-cp39-abi3-linux_x86_64.whl")
        self.wheel(HEADERS, name="other.whl").rename(folder / "other.whl")
        code, out = self.run_check(str(folder))
        self.assertEqual(code, 1)
        self.assertIn("other.whl: the description is empty", out)
        self.assertNotIn("linux_x86_64.whl:", out)

    def test_a_file_that_is_no_archive_fails(self) -> None:
        path = self.root / "broken.whl"
        path.write_text("not a zip file")
        code, out = self.run_check(str(path))
        self.assertEqual(code, 1)
        self.assertIn("cannot read the metadata", out)


if __name__ == "__main__":
    unittest.main()
