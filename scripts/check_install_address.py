#!/usr/bin/env python3
"""The install address of `cloacinactl` answers (CLOACINA-T-1601).

The install page, the README and the header of scripts/install.sh give one
command: `curl -fsSL <address> | bash`. The address of release 0.15.0 did
not resolve, and no check found it.

The check fails when:

- a file gives an address of `install.sh` that is not ADDRESS;
- no file gives ADDRESS;
- ADDRESS does not answer, or the answer is not the install script.

    python3 scripts/check_install_address.py

Standard library only. The check uses the network: a request that fails
gets more tries (scripts/fetch_retry.py).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path
from typing import Callable

import fetch_retry

ROOT = Path(__file__).resolve().parent.parent
ADDRESS = "https://raw.githubusercontent.com/colliery-io/cloacina/main/scripts/install.sh"
# The files that give the install command, and the folder of the docs pages.
FILES = ("README.md", "scripts/install.sh")
DOCS = Path("docs") / "src" / "content" / "docs"
INSTALL_URL = re.compile(r"https?://[^\s\"'`<>)|]+/install\.sh")
# Text that the install script has.
MARKS = ("#!/usr/bin/env bash", 'BINARY="cloacinactl"')


def fetch(url: str) -> str:
    """The body of url. Raises OSError when the address does not answer;
    `fetch_retry` gives the rule of the tries."""
    return fetch_retry.fetch(url).body.decode("utf-8", "replace")


def addresses(root: Path) -> list[tuple[str, int, str]]:
    """Each address of `install.sh` in the files: (path, line, address)."""
    paths = [root / name for name in FILES]
    paths += sorted(p for p in (root / DOCS).rglob("*") if p.suffix in (".md", ".mdx"))
    found = []
    for path in paths:
        if not path.is_file():
            continue
        for number, line in enumerate(path.read_text().splitlines(), start=1):
            for url in INSTALL_URL.findall(line):
                found.append((str(path.relative_to(root)), number, url))
    return found


def main(root: Path = ROOT, get: Callable[[str], str] = fetch) -> int:
    found = addresses(root)
    failures = [f"{path}:{number}: {url} is not the install address"
                for path, number, url in found if url != ADDRESS]
    if not any(url == ADDRESS for _, _, url in found):
        failures.append(f"no file gives the install address {ADDRESS}")
    try:
        body = get(ADDRESS)
    except OSError as error:
        failures.append(f"{ADDRESS} does not answer: {error}")
    else:
        if not all(mark in body for mark in MARKS):
            failures.append(f"{ADDRESS} answers, but not with the install script")
    for failure in failures:
        print(f"FAIL {failure}")
    if failures:
        print(f"The install address is ADDRESS in {Path(__file__).name}.")
        return 1
    print(f"OK {ADDRESS} answers, and {len(found)} places give it")
    return 0


if __name__ == "__main__":
    sys.exit(main())
