"""Unit tests of `scripts/check_package_authors.py` (CLOACINA-T-1649).

    python3 -I scripts/tests/test_check_package_authors.py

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

import check_package_authors as check

# An address of the reserved domain of RFC 2606.
ADDRESS = "robin@example.com"


class PackageAuthors(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.names: list[str] = []

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, path: str, text: str) -> None:
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
        self.names.append(path)

    def faults(self) -> list[str]:
        return check.faults(self.root, self.names)

    def test_fails_on_an_email_in_a_workspace_manifest(self) -> None:
        self.write("Cargo.toml",
                   f'[workspace.package]\nauthors = ["Robin <{ADDRESS}>"]\n')
        self.assertEqual(self.faults(), [
            "Cargo.toml: `authors` has an email address; keep the name only"])

    def test_fails_on_an_email_in_a_python_manifest(self) -> None:
        self.write("clients/python/pyproject.toml",
                   f'[project]\nauthors = [{{ name = "Robin", email = "{ADDRESS}" }}]\n')
        self.assertEqual(len(self.faults()), 1)

    def test_fails_on_an_email_on_a_later_line(self) -> None:
        self.write("pyproject.toml",
                   f'[project]\nmaintainers = [\n    {{name = "Robin"}},\n'
                   f'    {{name = "Sam", email = "{ADDRESS}"}},\n]\n')
        self.assertEqual(self.faults(), [
            "pyproject.toml: `maintainers` has an email address; keep the name only"])

    def test_fails_on_an_email_in_a_package_json(self) -> None:
        self.write("a/package.json", f'{{"author": "Robin <{ADDRESS}>"}}')
        self.write("b/package.json",
                   f'{{"contributors": [{{"name": "Sam", "email": "{ADDRESS}"}}]}}')
        self.assertEqual(len(self.faults()), 2)

    def test_fails_on_an_email_of_a_chart_maintainer(self) -> None:
        self.write("charts/x/Chart.yaml",
                   f"name: x\nmaintainers:\n  - name: Robin\n    email: {ADDRESS}\nkeywords:\n  - x\n")
        self.assertEqual(len(self.faults()), 1)

    def test_does_not_print_the_address(self) -> None:
        self.write("Cargo.toml", f'[package]\nauthors = ["Robin <{ADDRESS}>"]\n')
        self.assertNotIn(ADDRESS, "".join(self.faults()))

    def test_passes_on_names_only(self) -> None:
        self.write("Cargo.toml", '[package]\nauthors = ["Robin"]\n')
        self.write("pyproject.toml", '[project]\nauthors = [{ name = "Robin" }]\n')
        self.write("package.json", '{"author": "Robin", "name": "@scope/pkg"}')
        self.write("Chart.yaml",
                   "maintainers:\n  - name: Robin\n    url: https://github.com/colliery-io\n")
        self.assertEqual(self.faults(), [])

    def test_an_address_outside_the_authors_is_not_a_fault(self) -> None:
        self.write("Cargo.toml",
                   '[package]\nauthors = ["Robin"]\n'
                   'repository = "ssh://git@github.com/colliery-io/cloacina"\n')
        self.write("Chart.yaml",
                   f"maintainers:\n  - name: Robin\nsources:\n  - mailto:{ADDRESS}\n")
        self.assertEqual(self.faults(), [])

    def test_code_of_other_projects_is_not_read(self) -> None:
        self.write("ui/vendor/x/Cargo.toml",
                   f'[package]\nauthors = ["Robin <{ADDRESS}>"]\n')
        self.assertEqual(self.faults(), [])

    def test_the_manifests_of_the_repository_name_no_email(self) -> None:
        self.assertEqual(check.faults(check.ROOT, check.tracked(check.ROOT)), [])


if __name__ == "__main__":
    unittest.main()
