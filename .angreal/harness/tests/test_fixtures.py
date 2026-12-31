"""Unit tests of `harness.fixtures`."""

import shutil
import tempfile
import unittest
from pathlib import Path

from harness import fixtures
from harness.paths import FIXTURES, REPO_ROOT


class Stage(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)

    def texts(self, staged):
        return {rel: (staged / rel).read_text() for rel in fixtures.RUST_FIXTURE_FILES}

    def test_writes_the_workspace(self):
        for text in self.texts(fixtures.stage_fixture(self.home, "compiler-happy-rust")).values():
            self.assertNotIn(fixtures.WORKSPACE_MARK, text)
        cargo = (self.home / "staged-compiler-happy-rust" / "Cargo.toml").read_text()
        self.assertIn(f"{REPO_ROOT}/crates/", cargo)

    def test_the_workspace_of_the_compiler_image(self):
        staged = fixtures.stage_fixture(
            self.home, "compiler-happy-rust", workspace=fixtures.COMPILER_IMAGE_WORKSPACE
        )
        self.assertIn('"/workspace/crates/', (staged / "Cargo.toml").read_text())

    def test_name_and_version(self):
        staged = fixtures.stage_fixture(self.home, "compiler-happy-rust", rename_to="other-name", version="0.2.0")
        self.assertEqual(staged.name, "staged-other-name")
        texts = self.texts(staged)
        self.assertIn('version = "0.2.0"', texts["package.toml"])
        self.assertIn('name = "other-name"', texts["Cargo.toml"])
        self.assertNotIn("compiler-happy-rust", "".join(texts.values()))

    def test_a_second_stage_replaces_the_first(self):
        staged = fixtures.stage_fixture(self.home, "compiler-happy-rust")
        (staged / "left.txt").write_text("x")
        fixtures.stage_fixture(self.home, "compiler-happy-rust")
        self.assertFalse((staged / "left.txt").exists())

    def test_version_dependencies(self):
        staged = fixtures.stage_fixture(self.home, "compiler-happy-rust", version_dependencies=True)
        self.assertNotIn(f'path = "{REPO_ROOT}/crates', (staged / "Cargo.toml").read_text())

    def test_version_dependencies_keep_the_features(self):
        self.assertEqual(
            fixtures.with_version_dependencies(
                'a = { path = "__WORKSPACE__/crates/a", features = ["x"] }\n'
                'b = { path = "__WORKSPACE__/crates/b" }\nc = { path = "../c" }\n'
            ),
            'a = { version = "0.10", features = ["x"] }\nb = "0.10"\nc = { path = "../c" }\n',
        )

    def test_a_copy_keeps_its_target_folder(self):
        source = FIXTURES / "compiler-happy-rust"
        copy = fixtures.copy_package(source, self.home / "copy", "/workspace")
        (copy / "target").mkdir()
        fixtures.copy_package(source, self.home / "copy", "/workspace")
        self.assertTrue((copy / "target").is_dir())
        self.assertIn('"/workspace/crates/', (copy / "Cargo.toml").read_text())

    def test_a_copy_loses_the_files_that_the_source_lost(self):
        # CLOACINA-T-1691: a `build.rs` that the fixture lost broke the build.
        source, copy = self.home / "source", self.home / "copy"
        (source / "src" / "old").mkdir(parents=True)
        for name in ("Cargo.toml", "build.rs", "src/lib.rs", "src/old/mod.rs"):
            (source / name).write_text("x")
        fixtures.copy_package(source, copy)
        (copy / "target").mkdir()
        (copy / "target" / "built").write_text("x")
        (source / "build.rs").unlink()
        shutil.rmtree(source / "src" / "old")
        fixtures.copy_package(source, copy)
        self.assertEqual(
            sorted(str(path.relative_to(copy)) for path in copy.rglob("*") if path.is_file()),
            ["Cargo.toml", "src/lib.rs", "target/built"],
        )

    def test_a_folder_that_is_not_for_staging_is_refused(self):
        source = FIXTURES / "compiler-happy-rust"
        with self.assertRaisesRegex(ValueError, "is not a staging folder"):
            fixtures.copy_package(source, FIXTURES / "reactor-only-rust")
        self.assertTrue((FIXTURES / "reactor-only-rust" / "Cargo.toml").is_file())
