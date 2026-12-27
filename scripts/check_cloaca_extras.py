#!/usr/bin/env python3
"""No file names an extra of `cloaca` that does not exist (CLOACINA-T-1647).

The tutorials of release 0.15.0 said `pip install cloaca[sqlite]` and
`pip install cloaca[postgres]`. The package has no extras: one wheel holds
the two backends, and the database URL chooses one.

The check reads the extras that the manifest
`crates/cloacina-python/pyproject.toml` declares, in the table
`[project.optional-dependencies]`. It fails when a tracked file names
`cloaca[<extra>]` with an extra that is not one of them.

    python3 scripts/check_cloaca_extras.py

`CHANGELOG.md` and the `.metis/` archive record history, and the check does
not read them. Standard library only, and no network.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = "crates/cloacina-python/pyproject.toml"
# `cloaca[a]` and `cloaca[a,b]`, with or without quotes around the name.
EXTRAS = re.compile(r"\bcloaca\[([A-Za-z0-9_.,\s-]+)\]")
EXTRAS_TABLE = re.compile(r"^\[project\.optional-dependencies\]\s*$(.*?)(?=^\[|\Z)",
                          re.MULTILINE | re.DOTALL)
KEY = re.compile(r'^\s*"?([A-Za-z0-9_.-]+)"?\s*=', re.MULTILINE)
# History, and this check and its tests.
SKIPPED = ("CHANGELOG.md", ".metis/", "scripts/check_cloaca_extras.py",
           "scripts/tests/test_check_cloaca_extras.py")


def normal(name: str) -> str:
    """The name of an extra as pip compares it."""
    return re.sub(r"[-_.]+", "-", name.strip()).lower()


def declared(manifest: str) -> set[str]:
    """The extras of a pyproject.toml."""
    table = EXTRAS_TABLE.search(manifest)
    return {normal(key) for key in KEY.findall(table.group(1))} if table else set()


def tracked(root: Path) -> list[str]:
    """Each file of the repository that git tracks."""
    listed = subprocess.run(["git", "ls-files", "-z"], cwd=root, check=True,
                            capture_output=True, text=True)
    return [name for name in listed.stdout.split("\0") if name]


def faults(root: Path, names: list[str]) -> list[str]:
    """Each place in the files that names an extra the manifest does not declare."""
    extras = declared((root / MANIFEST).read_text())
    found = []
    for name in names:
        if name.startswith(SKIPPED) or not (root / name).is_file():
            continue
        try:
            lines = (root / name).read_text().splitlines()
        except UnicodeDecodeError:
            continue
        for number, line in enumerate(lines, start=1):
            for group in EXTRAS.findall(line):
                for extra in group.split(","):
                    if normal(extra) not in extras:
                        found.append(f"{name}:{number}: cloaca[{extra.strip()}] "
                                     "is not an extra of the package")
    return found


def main(root: Path = ROOT) -> int:
    names = tracked(root)
    found = faults(root, names)
    for fault in found:
        print(f"FAIL {fault}")
    if found:
        print(f"The extras of the package are in {MANIFEST}. "
              "With no extra, the install line is `pip install cloaca`.")
        return 1
    print(f"OK no file of {len(names)} names an extra that {MANIFEST} does not declare")
    return 0


if __name__ == "__main__":
    sys.exit(main())
