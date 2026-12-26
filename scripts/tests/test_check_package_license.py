"""Unit tests of `scripts/check_package_license.py` (CLOACINA-T-1646).

    python3 -I scripts/tests/test_check_package_license.py

Standard library only, and no network.
"""

from __future__ import annotations

import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_package_license as check

WORKSPACE = '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.1.0"\nlicense = "Apache-2.0"\n'
APACHE_TEXT = "\n      Apache License\n   Version 2.0, January 2004\n"
CLASSIFIER = "License :: OSI Approved :: Apache Software License"


def pyproject(license_line: str, classifiers: tuple[str, ...] = (CLASSIFIER,)) -> str:
    lines = "".join(f'    "{classifier}",\n' for classifier in classifiers)
    return ('[project]\nname = "cloaca"\nreadme = "README.md"\n'
            f"{license_line}\nclassifiers = [\n{lines}]\n\n[project.urls]\n")


class PackageLicense(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.names: list[str] = []
        (self.root / "Cargo.toml").write_text(WORKSPACE)
        (self.root / "LICENSE").write_text(APACHE_TEXT)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
        if path.rsplit("/", 1)[-1] in check.MANIFESTS and path not in self.names:
            self.names.append(path)

    def faults(self) -> list[str]:
        return check.faults(self.root, self.names)

    # The fault of `cloaca` 0.15.0.

    def test_fails_on_the_manifest_of_cloaca_0_15_0(self) -> None:
        path = "crates/cloacina-python/pyproject.toml"
        self.write(path, pyproject(
            'license = {text = "MIT OR Apache-2.0"}',
            ("License :: OSI Approved :: MIT License", CLASSIFIER)))
        self.assertEqual(self.faults(), [
            f"{path}: the license is MIT OR Apache-2.0; the workspace says Apache-2.0",
            f'{path}: the classifier "License :: OSI Approved :: MIT License" '
            + "is not the one of Apache-2.0"])

    def test_passes_on_a_python_manifest_with_the_license_of_the_workspace(self) -> None:
        self.write("crates/cloacina-python/pyproject.toml",
                   pyproject('license = {text = "Apache-2.0"}'))
        self.write("clients/python/pyproject.toml", pyproject('license = "Apache-2.0"'))
        self.assertEqual(self.faults(), [])

    def test_fails_on_a_python_manifest_that_names_a_license_file(self) -> None:
        self.write("clients/python/pyproject.toml", pyproject('license = {file = "LICENSE"}'))
        self.assertEqual(len(self.faults()), 1)

    def test_fails_on_a_python_package_with_no_license(self) -> None:
        self.write("clients/python/pyproject.toml", pyproject("", ()))
        self.assertEqual(self.faults(), [
            "clients/python/pyproject.toml: states no license; the workspace says Apache-2.0"])

    def test_passes_on_an_example_with_no_license(self) -> None:
        self.write("examples/first/pyproject.toml", pyproject("", ()))
        self.write("examples/first/Cargo.toml", '[package]\nname = "first"\n')
        self.assertEqual(self.faults(), [])

    def test_fails_on_an_example_with_a_different_license(self) -> None:
        self.write("examples/first/Cargo.toml", '[package]\nname = "first"\nlicense = "MIT"\n')
        self.assertEqual(len(self.faults()), 1)

    # The readme of a Python manifest.

    def test_fails_on_a_readme_section_that_names_a_different_license(self) -> None:
        self.write("clients/python/pyproject.toml", pyproject('license = "Apache-2.0"'))
        self.write("clients/python/README.md", "# Client\n\n## License\n\nMIT.\n\n## More\n\nApache-2.0\n")
        self.assertEqual(self.faults(), [
            "clients/python/README.md: the license section does not name Apache-2.0"])

    def test_passes_on_a_readme_that_names_the_license_or_has_no_section(self) -> None:
        self.write("clients/python/pyproject.toml", pyproject('license = "Apache-2.0"'))
        self.write("clients/python/README.md", "# Client\n\n## License\n\nApache License 2.0.\n")
        self.write("crates/cloacina-python/pyproject.toml", pyproject('license = "Apache-2.0"'))
        self.write("crates/cloacina-python/README.md", "# Bindings\n\nNo section.\n")
        self.assertEqual(self.faults(), [])

    # Crates.

    def test_passes_on_a_crate_that_takes_the_license_of_the_workspace(self) -> None:
        self.write("crates/one/Cargo.toml", '[package]\nname = "one"\nlicense.workspace = true\n')
        self.write("crates/two/Cargo.toml", '[package]\nname = "two"\nlicense = { workspace = true }\n')
        self.write("providers/three/Cargo.toml", '[package]\nname = "three"\nlicense = "Apache-2.0"\n')
        self.assertEqual(self.faults(), [])

    def test_fails_on_a_crate_with_a_different_license(self) -> None:
        self.write("providers/three/Cargo.toml", '[package]\nname = "three"\nlicense = "MIT"\n')
        self.assertEqual(self.faults(), [
            "providers/three/Cargo.toml: the license is MIT; the workspace says Apache-2.0"])

    def test_fails_on_a_crate_that_names_a_license_file(self) -> None:
        self.write("crates/one/Cargo.toml", '[package]\nname = "one"\nlicense-file = "LICENSE"\n')
        self.assertEqual(len(self.faults()), 1)

    def test_fails_on_a_crate_to_publish_with_no_license(self) -> None:
        self.write("crates/one/Cargo.toml", '[package]\nname = "one"\n\n[dependencies]\n')
        self.assertEqual(self.faults(), [
            "crates/one/Cargo.toml: states no license; the workspace says Apache-2.0"])

    def test_passes_on_a_crate_that_is_not_published_with_no_license(self) -> None:
        self.write("providers/three/certify/Cargo.toml",
                   '[package]\nname = "certify"\npublish = false\n')
        self.assertEqual(self.faults(), [])

    def test_does_not_read_a_license_key_of_a_different_table(self) -> None:
        self.write("crates/one/Cargo.toml",
                   '[package]\nname = "one"\nlicense.workspace = true\n\n'
                   '[package.metadata.other]\nlicense = "MIT"\n')
        self.assertEqual(self.faults(), [])

    # npm packages and charts.

    def test_fails_on_an_npm_package_with_a_different_or_no_license(self) -> None:
        self.write("clients/typescript/package.json", '{"name": "client", "license": "MIT"}')
        self.write("clients/other/package.json", '{"name": "other"}')
        self.assertEqual(len(self.faults()), 2)

    def test_passes_on_npm_packages_that_agree_or_are_private(self) -> None:
        self.write("clients/typescript/package.json", '{"name": "client", "license": "Apache-2.0"}')
        self.write("docs/package.json", '{"name": "docs", "private": true}')
        self.assertEqual(self.faults(), [])

    def test_reads_the_license_annotation_of_a_chart(self) -> None:
        self.write("charts/one/Chart.yaml", "apiVersion: v2\nname: one\n")
        self.assertEqual(self.faults(), [])
        self.write("charts/two/Chart.yaml",
                   "apiVersion: v2\nname: two\nannotations:\n  artifacthub.io/license: MIT\n")
        self.assertEqual(self.faults(), [
            "charts/two/Chart.yaml: the license is MIT; the workspace says Apache-2.0"])

    def test_skips_the_code_of_other_projects(self) -> None:
        self.write("ui/vendor/lib/package.json", '{"name": "lib", "license": "MIT"}')
        self.assertEqual(self.faults(), [])

    # The workspace and the LICENSE file.

    def test_fails_when_the_license_file_is_a_different_text(self) -> None:
        (self.root / "LICENSE").write_text("MIT License\n\nCopyright\n")
        self.assertEqual(self.faults(), ["LICENSE: is not the text of Apache-2.0"])

    def test_fails_when_the_workspace_states_no_license_or_one_not_known(self) -> None:
        (self.root / "Cargo.toml").write_text("[workspace.package]\nversion = \"0.1.0\"\n")
        self.assertEqual(self.faults(), ["Cargo.toml: [workspace.package] states no license"])
        (self.root / "Cargo.toml").write_text('[workspace.package]\nlicense = "MIT"\n')
        self.assertIn("does not know the license MIT", self.faults()[0])

    # The repository.

    def test_the_repository_passes(self) -> None:
        self.assertEqual(check.faults(check.ROOT, check.tracked(check.ROOT)), [])

    def test_the_readme_of_cloaca_names_the_license(self) -> None:
        readme = (check.ROOT / "crates/cloacina-python/README.md").read_text()
        self.assertIn("Apache License 2.0", check.section(readme) or "")


if __name__ == "__main__":
    unittest.main()
