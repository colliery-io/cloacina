"""Unit tests of `scripts/check_crate_metadata.py` (CLOACINA-T-1690).

    python3 -I scripts/tests/test_check_crate_metadata.py

Standard library only, and no network.
"""

from __future__ import annotations

import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import check_crate_metadata as check

FULL = {
    "name": "cloacina-full", "publish": None, "description": "A crate.", "authors": ["Robin"],
    "license": "Apache-2.0", "repository": "https://example.com/r",
    "documentation": "https://example.com/d", "readme": "README.md",
}


def faults(*packages: dict) -> list[str]:
    return check.faults({"packages": list(packages)})


class CrateMetadata(unittest.TestCase):
    def test_a_crate_with_each_field_passes(self) -> None:
        self.assertEqual(faults(FULL), [])

    def test_fails_on_the_manifest_of_cloacina_computation_graph_0_15_0(self) -> None:
        crate = FULL | {"name": "cloacina-computation-graph", "authors": [], "repository": None,
                        "documentation": None, "readme": None}
        self.assertEqual(faults(FULL, crate), [
            "cloacina-computation-graph: states no authors, repository, documentation, readme"])

    def test_a_crate_that_is_not_published_needs_no_field(self) -> None:
        self.assertEqual(faults(FULL | {"publish": [], "repository": None}), [])

    def test_a_crate_for_one_registry_is_published(self) -> None:
        self.assertEqual(len(faults(FULL | {"publish": ["crates-io"], "readme": None})), 1)


if __name__ == "__main__":
    unittest.main()
