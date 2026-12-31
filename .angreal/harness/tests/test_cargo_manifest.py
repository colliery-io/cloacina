"""Tests of harness/cargo.py: the facts from a manifest."""

import tempfile
import unittest
from pathlib import Path

from harness.cargo import is_standalone_workspace, is_template_manifest, with_core_pins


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


class WithCorePins(unittest.TestCase):
    def test_each_core_crate_moves(self):
        manifest = (
            '[package]\nversion = "0.1.0"\n\n[dependencies]\n'
            'cloacina-workflow = { version = "0.16", features = ["packaged"] }\n'
            'cloacina-workflow-plugin = "0.16"\n'
            'cloacina-provider-fs = "0.1"\nserde_json = "1.0"\n'
        )
        self.assertEqual(
            with_core_pins(manifest, "0.15.2"), manifest.replace('"0.16"', '"0.15"')
        )

    def test_no_core_crate(self):
        with self.assertRaises(ValueError):
            with_core_pins('[dependencies]\nserde = "1"\n', "0.15.0")


if __name__ == "__main__":
    unittest.main()
