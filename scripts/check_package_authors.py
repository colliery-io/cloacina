#!/usr/bin/env python3
"""No manifest names an author email (CLOACINA-T-1649).

The repository is public, and each address of the project is on GitHub. A
manifest names its authors by name only.

The check reads each manifest that git tracks (`Cargo.toml`,
`pyproject.toml`, `package.json`, `Chart.yaml`) and fails when the authors,
the maintainers or the contributors of one have an email address.

    python3 scripts/check_package_authors.py

Standard library only, and no network.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFESTS = ("Cargo.toml", "pyproject.toml", "package.json", "Chart.yaml")
# Code of other projects, with its own authors.
SKIP = ("ui/vendor/", "node_modules/")
KEYS = ("author", "authors", "maintainers", "contributors")

EMAIL = re.compile(r"[\w.+-]+@[\w-]+(\.[\w-]+)+")
# `authors = [...]` or `author = "..."`, on one line or on more.
TOML_VALUE = re.compile(
    rf"^({'|'.join(KEYS)})\s*=\s*(\[.*?\]|\"[^\"]*\")", re.MULTILINE | re.DOTALL)
# `maintainers:` and the lines below it that belong to it.
YAML_VALUE = re.compile(
    rf"^({'|'.join(KEYS)}):[^\n]*\n((?:[ \t-][^\n]*\n?|\n)*)", re.MULTILINE)


def people(kind: str, text: str) -> list[tuple[str, str]]:
    """Each (key, value as text) of the manifest that names people."""
    if kind == "package.json":
        package = json.loads(text)
        return [(name, json.dumps(package[name])) for name in KEYS if name in package]
    if kind == "Chart.yaml":
        return [(found.group(1), found.group(0)) for found in YAML_VALUE.finditer(text)]
    return [(found.group(1), found.group(2)) for found in TOML_VALUE.finditer(text)]


def tracked(root: Path) -> list[str]:
    """Each manifest that git tracks."""
    listing = subprocess.run(["git", "ls-files"], cwd=root, check=True,
                             capture_output=True, text=True).stdout
    return [name for name in listing.splitlines()
            if name.rsplit("/", 1)[-1] in MANIFESTS]


def faults(root: Path, names: list[str]) -> list[str]:
    """Each manifest of `names` that names an email. The address is not printed."""
    found = []
    for path in sorted(names):
        if any(part in path for part in SKIP):
            continue
        kind = path.rsplit("/", 1)[-1]
        found += [f"{path}: `{name}` has an email address; keep the name only"
                  for name, value in people(kind, (root / path).read_text())
                  if EMAIL.search(value)]
    return found


def main(root: Path = ROOT) -> int:
    names = tracked(root)
    errors = faults(root, names)
    for error in errors:
        print(f"FAIL {error}")
    if errors:
        return 1
    print(f"OK {len(names)} manifests name no author email")
    return 0


if __name__ == "__main__":
    sys.exit(main())
