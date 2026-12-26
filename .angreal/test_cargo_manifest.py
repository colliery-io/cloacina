"""Tests of cargo_manifest.py.

    python3 -I .angreal/test_cargo_manifest.py

Standard library only. Quick Checks of ci.yml runs it (CLOACINA-T-1658).
"""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from cargo_manifest import is_standalone_workspace, is_template_manifest


def project(root: Path, name: str, manifest: str) -> Path:
    path = root / name
    path.mkdir(parents=True)
    (path / "Cargo.toml").write_text(manifest, encoding="utf-8")
    return path


class IsStandaloneWorkspace(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        (self.root / "Cargo.toml").write_text(
            "[workspace]\nmembers = [\"crates/a\"]\n\n[workspace.dependencies]\nserde = \"1\"\n",
            encoding="utf-8",
        )

    def tearDown(self):
        self._tmp.cleanup()

    def test_workspace_first(self):
        p = project(self.root, "examples/first", "[workspace]\n\n[package]\nname = \"first\"\n")
        self.assertTrue(is_standalone_workspace(p, self.root))

    def test_workspace_after_package(self):
        # The form of every example in the repository.
        p = project(
            self.root,
            "examples/after",
            "[package]\nname = \"after\"\n\n[package.metadata.cargo-machete]\nignored = []\n\n"
            "[workspace]\n\n[dependencies]\nserde = \"1\"\n",
        )
        self.assertTrue(is_standalone_workspace(p, self.root))

    def test_member_without_workspace(self):
        p = project(self.root, "crates/a", "[package]\nname = \"a\"\n\n[dependencies]\nserde = \"1\"\n")
        self.assertFalse(is_standalone_workspace(p, self.root))

    def test_workspace_sub_table_only(self):
        p = project(self.root, "crates/b", "[package]\nname = \"b\"\n\n[workspace.metadata]\nx = 1\n")
        self.assertFalse(is_standalone_workspace(p, self.root))

    def test_commented_header(self):
        p = project(self.root, "crates/c", "[package]\nname = \"c\"\n# [workspace]\n")
        self.assertFalse(is_standalone_workspace(p, self.root))

    def test_repo_root(self):
        self.assertFalse(is_standalone_workspace(self.root, self.root))

    def test_no_manifest(self):
        path = self.root / "empty"
        path.mkdir()
        self.assertFalse(is_standalone_workspace(path, self.root))


class IsTemplateManifest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def test_placeholder_in_a_dependency_path(self):
        p = project(
            self.root,
            "examples/fixtures/t",
            "[package]\nname = \"t\"\n\n[workspace]\n\n[dependencies]\n"
            "cloacina = { path = \"__WORKSPACE__/crates/cloacina\" }\n",
        )
        self.assertTrue(is_template_manifest(p))

    def test_real_project(self):
        p = project(self.root, "examples/real", "[package]\nname = \"real\"\n\n[workspace]\n")
        self.assertFalse(is_template_manifest(p))

    def test_no_manifest(self):
        path = self.root / "empty"
        path.mkdir()
        self.assertFalse(is_template_manifest(path))


if __name__ == "__main__":
    unittest.main()
