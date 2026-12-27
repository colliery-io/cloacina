#!/usr/bin/env python3
"""Each manifest states the license of the workspace (CLOACINA-T-1646).

The `cloaca` package 0.15.0 said `MIT OR Apache-2.0` with an MIT classifier.
The workspace manifest and the `LICENSE` file say Apache-2.0.

The license of the repository is the `license` of `[workspace.package]` in
the root `Cargo.toml`. The check reads each manifest that git tracks
(`Cargo.toml`, `pyproject.toml`, `package.json`, `Chart.yaml`) and fails
when:

- a manifest states a different license, or names a license file in place
  of the license;
- a Python manifest has a `License ::` classifier of a different license;
- the readme of a Python manifest has a license section that does not name
  the license;
- a manifest of a package that can be published states no license (a crate
  without `publish = false`, a Python package, an npm package that is not
  private; the examples are not published);
- the `LICENSE` file is not the text of that license.

A Helm chart has no license field. The check reads the annotation
`artifacthub.io/license` when a chart has one.

    python3 scripts/check_package_license.py

Standard library only, and no network.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKSPACE = "Cargo.toml"
LICENSE_FILE = "LICENSE"
MANIFESTS = ("Cargo.toml", "pyproject.toml", "package.json", "Chart.yaml")
# Code of other projects, with its own license.
SKIP = ("ui/vendor/", "node_modules/")
# The examples are not published: a manifest there may state no license.
NOT_PUBLISHED = ("examples/",)

# What the check knows of a license: its Python classifier, the first line
# of its text, and the names that a readme can give it.
KNOWN = {
    "Apache-2.0": {
        "classifier": "License :: OSI Approved :: Apache Software License",
        "title": "Apache License",
        "names": ("Apache-2.0", "Apache License 2.0", "Apache License, Version 2.0"),
    },
}

STRING = r'"([^"]*)"'
HEADING = re.compile(r"^#+\s*licen[sc]e\b.*$", re.MULTILINE | re.IGNORECASE)


def table(text: str, name: str) -> str | None:
    """The body of one table of a TOML file, or None."""
    found = re.search(rf"^\[{re.escape(name)}\]\s*$(.*?)(?=^\[|\Z)", text,
                      re.MULTILINE | re.DOTALL)
    return found.group(1) if found else None


def key(body: str, pattern: str) -> re.Match | None:
    return re.search(rf"^{pattern}", body, re.MULTILINE)


def workspace_license(text: str) -> str | None:
    """The `license` of `[workspace.package]`, or None."""
    found = key(table(text, "workspace.package") or "", rf"license\s*=\s*{STRING}")
    return found.group(1) if found else None


def stated(path: str, value: str | None, expected: str, published: bool) -> list[str]:
    """The faults of the license that one manifest states."""
    if value is None:
        return [f"{path}: states no license; the workspace says {expected}"] if published else []
    if value != expected:
        return [f"{path}: the license is {value}; the workspace says {expected}"]
    return []


def cargo_faults(path: str, text: str, expected: str) -> list[str]:
    body = table(text, "package")
    if body is None:
        return []
    if key(body, r"license-file\s*="):
        return [f"{path}: names a license file; state license = \"{expected}\""]
    if key(body, r"license(\.workspace\s*=\s*true|\s*=\s*\{\s*workspace\s*=\s*true\s*\})"):
        return []
    found = key(body, rf"license\s*=\s*{STRING}")
    published = not key(body, r"publish\s*=\s*false") and not path.startswith(NOT_PUBLISHED)
    return stated(path, found.group(1) if found else None, expected, published)


def section(readme: str) -> str | None:
    """The license section of a Markdown text, or None."""
    heading = HEADING.search(readme)
    if heading is None:
        return None
    rest = readme[heading.end():]
    following = re.search(r"^#+\s", rest, re.MULTILINE)
    return rest[:following.start()] if following else rest


def pyproject_faults(path: str, text: str, expected: str, root: Path) -> list[str]:
    body = table(text, "project")
    if body is None:
        return []
    if key(body, r"license\s*=\s*\{\s*file\s*="):
        return [f"{path}: names a license file; state license = \"{expected}\""]
    found = (key(body, rf"license\s*=\s*{STRING}")
             or key(body, rf"license\s*=\s*\{{\s*text\s*=\s*{STRING}\s*\}}"))
    faults = stated(path, found.group(1) if found else None, expected,
                    not path.startswith(NOT_PUBLISHED))
    faults += [f"{path}: the classifier \"{classifier}\" is not the one of {expected}"
               for classifier in re.findall(r'"(License ::[^"]*)"', body)
               if classifier != KNOWN[expected]["classifier"]]
    readme = key(body, rf"readme\s*=\s*{STRING}")
    if readme:
        file = (root / path).parent / readme.group(1)
        part = section(file.read_text()) if file.is_file() else None
        if part is not None and not any(name in part for name in KNOWN[expected]["names"]):
            faults.append(f"{Path(path).parent.as_posix()}/{readme.group(1)}: "
                          f"the license section does not name {expected}")
    return faults


def package_json_faults(path: str, text: str, expected: str) -> list[str]:
    package = json.loads(text)
    value = package.get("license")
    published = not package.get("private", False) and not path.startswith(NOT_PUBLISHED)
    return stated(path, value if value is None else str(value), expected, published)


def chart_faults(path: str, text: str, expected: str) -> list[str]:
    found = re.search(r"^\s+artifacthub\.io/license:\s*[\"']?([^\"'\s#]+)", text, re.MULTILINE)
    return stated(path, found.group(1) if found else None, expected, False)


def license_file_faults(root: Path, expected: str) -> list[str]:
    file = root / LICENSE_FILE
    lines = file.read_text().split("\n") if file.is_file() else []
    first = next((line.strip() for line in lines if line.strip()), "")
    if first != KNOWN[expected]["title"]:
        return [f"{LICENSE_FILE}: is not the text of {expected}"]
    return []


def tracked(root: Path) -> list[str]:
    """Each manifest that git tracks."""
    listing = subprocess.run(["git", "ls-files"], cwd=root, check=True,
                             capture_output=True, text=True).stdout
    return [name for name in listing.splitlines()
            if name.rsplit("/", 1)[-1] in MANIFESTS]


def faults(root: Path, names: list[str]) -> list[str]:
    """Each fault of the manifests `names`, for the workspace in `root`."""
    expected = workspace_license((root / WORKSPACE).read_text())
    if expected is None:
        return [f"{WORKSPACE}: [workspace.package] states no license"]
    if expected not in KNOWN:
        return [(f"{WORKSPACE}: the check does not know the license {expected}; "
                 "add it to KNOWN in scripts/check_package_license.py")]
    found = license_file_faults(root, expected)
    for path in sorted(names):
        if any(part in path for part in SKIP):
            continue
        text = (root / path).read_text()
        kind = path.rsplit("/", 1)[-1]
        if kind == "Cargo.toml":
            found += cargo_faults(path, text, expected)
        elif kind == "pyproject.toml":
            found += pyproject_faults(path, text, expected, root)
        elif kind == "package.json":
            found += package_json_faults(path, text, expected)
        else:
            found += chart_faults(path, text, expected)
    return found


def main(root: Path = ROOT) -> int:
    names = tracked(root)
    errors = faults(root, names)
    for error in errors:
        print(f"FAIL {error}")
    if errors:
        return 1
    print(f"OK {len(names)} manifests agree with the license of the workspace")
    return 0


if __name__ == "__main__":
    sys.exit(main())
