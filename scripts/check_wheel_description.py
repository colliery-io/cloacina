#!/usr/bin/env python3
"""The `cloaca` package has a description for PyPI (CLOACINA-T-1628).

The page of `cloaca` 0.15.0 on PyPI had no description: the manifest of the
package named no readme, and the description file of the repository was read
by no build.

With no argument, the check reads the manifest
`crates/cloacina-python/pyproject.toml`. It fails when the `[project]` table
names no `readme`, when the file is not there or is empty, or when the text
has a relative link. PyPI shows the text away from the repository, so a
relative link or image is broken there. It also fails when the `Cargo.toml`
of the folder does not name the same readme (CLOACINA-T-1649): with a
different one, the build of the source distribution gives a warning.

    python3 scripts/check_wheel_description.py

With arguments, the check reads the metadata of each built file: a wheel
(`.whl`), a source distribution (`.tar.gz`), or a folder of them. It fails
when a file has no description, or a description that is not Markdown.

    python3 scripts/check_wheel_description.py target/wheels

Standard library only, and no network.
"""

from __future__ import annotations

import re
import sys
import tarfile
import zipfile
from email.parser import Parser
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = "crates/cloacina-python"
README_KEY = re.compile(r'^readme\s*=\s*"([^"]+)"\s*$', re.MULTILINE)
# `[text](target)` and `![alt](target)`.
LINK = re.compile(r"\]\(\s*([^)\s]+)")


def readme_name(manifest: str, table_name: str = "project") -> str | None:
    """The `readme` of one table of a manifest, or None. The table is
    `[project]` of a pyproject.toml or `[package]` of a Cargo.toml."""
    table = re.search(rf"^\[{table_name}\]\s*$(.*?)(?=^\[|\Z)", manifest,
                      re.MULTILINE | re.DOTALL)
    found = README_KEY.search(table.group(1)) if table else None
    return found.group(1) if found else None


def relative_links(text: str) -> list[str]:
    """Each link target of the Markdown text that PyPI cannot open."""
    return [target for target in LINK.findall(text)
            if not target.startswith(("https://", "http://", "#", "mailto:"))]


def check_manifest(root: Path = ROOT) -> list[str]:
    """The faults of the manifest and of the file that it names."""
    manifest = root / PACKAGE / "pyproject.toml"
    name = readme_name(manifest.read_text())
    if name is None:
        return [f"{PACKAGE}/pyproject.toml: the [project] table names no readme"]
    crate = root / PACKAGE / "Cargo.toml"
    if readme_name(crate.read_text() if crate.is_file() else "", "package") != name:
        return [f"{PACKAGE}/Cargo.toml: the [package] table does not name the "
                f"readme of pyproject.toml; write readme = \"{name}\""]
    readme = root / PACKAGE / name
    if not readme.is_file():
        return [f"{PACKAGE}/{name}: the readme of the manifest is not there"]
    text = readme.read_text()
    if not text.strip():
        return [f"{PACKAGE}/{name}: the readme is empty"]
    return [f"{PACKAGE}/{name}: the link {target} is relative; PyPI cannot open it"
            for target in relative_links(text)]


def metadata(path: Path) -> str:
    """The text of METADATA (wheel) or of PKG-INFO (source distribution)."""
    if path.suffix == ".whl":
        with zipfile.ZipFile(path) as wheel:
            names = [name for name in wheel.namelist()
                     if name.endswith(".dist-info/METADATA")]
            if len(names) != 1:
                raise ValueError("no METADATA file")
            return wheel.read(names[0]).decode()
    with tarfile.open(path) as sdist:
        # The PKG-INFO of the package is the one nearest the top.
        names = sorted((name for name in sdist.getnames()
                        if name.endswith("PKG-INFO")), key=lambda name: name.count("/"))
        if not names:
            raise ValueError("no PKG-INFO file")
        return sdist.extractfile(names[0]).read().decode()


def check_built(path: Path) -> list[str]:
    """The faults of the description of one built file."""
    try:
        message = Parser().parsestr(metadata(path))
    except (OSError, ValueError, zipfile.BadZipFile, tarfile.TarError) as error:
        return [f"{path.name}: cannot read the metadata: {error}"]
    # Metadata 2.1 and later: the description is the body. Before: a header.
    description = message.get_payload() or message.get("Description", "")
    if not description.strip():
        return [f"{path.name}: the description is empty"]
    kind = message.get("Description-Content-Type", "")
    if not kind.startswith("text/markdown"):
        return [(f"{path.name}: Description-Content-Type is {kind or 'not set'}, "
                 "not text/markdown")]
    return []


def built_files(arguments: list[str]) -> list[Path]:
    """The wheels and source distributions that the arguments name."""
    files: list[Path] = []
    for argument in arguments:
        path = Path(argument)
        if path.is_dir():
            files += sorted(p for p in path.iterdir()
                            if p.name.endswith((".whl", ".tar.gz")))
        else:
            files.append(path)
    return files


def main(arguments: list[str], root: Path = ROOT) -> int:
    if arguments:
        files = built_files(arguments)
        if not files:
            print(f"FAIL no wheel and no source distribution in {' '.join(arguments)}")
            return 1
        errors = [error for path in files for error in check_built(path)]
        subject = f"{len(files)} built files have a Markdown description"
    else:
        errors = check_manifest(root)
        subject = f"the manifest of {PACKAGE} names a readme with no relative link"
    for error in errors:
        print(f"FAIL {error}")
    if errors:
        return 1
    print(f"OK {subject}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
