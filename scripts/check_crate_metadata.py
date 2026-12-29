#!/usr/bin/env python3
"""Each published crate states the fields of its crates.io page (CLOACINA-T-1690).

`cloacina-computation-graph` 0.15.0 states no author, no repository, no
documentation and no readme, so its page has no link to the project.

The check reads `cargo metadata`, which resolves `<field>.workspace = true`,
and fails when a crate of the root workspace that can be published states no
value for one of FIELDS. The providers are not members of the workspace: a
change of a provider manifest needs a release of that provider.

    python3 scripts/check_crate_metadata.py

Standard library only, and no network. It needs `cargo` on PATH.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIELDS = ("description", "authors", "license", "repository", "documentation", "readme")


def published(metadata: dict) -> list[dict]:
    """The crates that can be published. `publish = false` gives an empty list."""
    return [package for package in metadata["packages"] if package["publish"] != []]


def faults(metadata: dict) -> list[str]:
    out = []
    for package in sorted(published(metadata), key=lambda package: package["name"]):
        missing = [field for field in FIELDS if not package.get(field)]
        if missing:
            out.append(f"{package['name']}: states no {', '.join(missing)}")
    return out


def main() -> int:
    metadata = json.loads(subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT, check=True, capture_output=True, text=True).stdout)
    bad = faults(metadata)
    for line in bad:
        print(f"FAIL {line}")
    if bad:
        print("Take the value from the workspace: `<field>.workspace = true`.")
        return 1
    print(f"OK {len(published(metadata))} published crates state {', '.join(FIELDS)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
