"""Run the unit tests of the developer harness.

    /usr/bin/python3 -I .angreal/harness/tests/run.py

Needs the standard library only: no angreal, no Docker and no database.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
# The folder that holds the `harness` package.
sys.path.insert(0, str(HERE.parents[1]))


def main() -> int:
    names = sorted(f"harness.tests.{path.stem}" for path in HERE.glob("test_*.py"))
    suite = unittest.defaultTestLoader.loadTestsFromNames(names)
    result = unittest.TextTestRunner(verbosity=1).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
