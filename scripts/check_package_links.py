#!/usr/bin/env python3
"""Each link in the Helm chart files and the Python package files answers
(CLOACINA-T-1616).

The charts, the manifest of the Python package and the PyPI description of
release 0.15.0 had links to a domain that does not resolve, and no check
found them.

The check opens each http(s) link in:

- `charts/*/Chart.yaml`, `README.md`, `README.md.gotmpl`, `values.yaml` and
  `templates/NOTES.txt`;
- `crates/cloacina-python/pyproject.toml`;
- `crates/cloacina-python/README.md`, the description of the package on PyPI.

It fails when a link does not answer. A link to an example host is not
opened: `localhost`, a host with no dot (a service name), a host under
`example.com`, `example.org`, `example.net`, `.example`, `.invalid` or
`.test`.

    python3 scripts/check_package_links.py

Standard library only. The check uses the network: a request that fails
gets more tries (scripts/fetch_retry.py).
"""

from __future__ import annotations

import re
import sys
from collections.abc import Callable
from pathlib import Path
from urllib.parse import urlsplit

import fetch_retry

ROOT = Path(__file__).resolve().parent.parent
CHART_FILES = ("Chart.yaml", "README.md", "README.md.gotmpl", "values.yaml",
               "templates/NOTES.txt")
FILES = ("crates/cloacina-python/pyproject.toml", "crates/cloacina-python/README.md")
LINK = re.compile(r"https?://[^\s\"'`<>()\[\]|,]+")
EXAMPLE_HOSTS = ("example.com", "example.org", "example.net", "example",
                 "invalid", "test", "localhost")


def is_example(url: str) -> bool:
    """True for a link that no reader is meant to open."""
    host = urlsplit(url).hostname or ""
    if "." not in host:
        return True
    return any(host == name or host.endswith("." + name) for name in EXAMPLE_HOSTS)


def fetch(url: str) -> None:
    """Open url. Raises OSError when the address does not answer;
    `fetch_retry` gives the rule of the tries."""
    fetch_retry.fetch(url, headers={"User-Agent": "cloacina-link-check"}, limit=1)


def links(root: Path) -> list[tuple[str, int, str]]:
    """Each link to open in the files: (path, line, link)."""
    paths = [chart / name
             for chart in sorted((root / "charts").glob("*")) for name in CHART_FILES]
    paths += [root / name for name in FILES]
    found = []
    for path in paths:
        if not path.is_file():
            continue
        for number, line in enumerate(path.read_text().splitlines(), start=1):
            for url in LINK.findall(line):
                url = url.rstrip(".")
                if not is_example(url):
                    found.append((str(path.relative_to(root)), number, url))
    return found


def main(root: Path = ROOT, get: Callable[[str], None] = fetch) -> int:
    found = links(root)
    errors: dict[str, str] = {}
    for url in sorted({url for _, _, url in found}):
        try:
            get(url)
        except OSError as error:
            errors[url] = str(error)
    failures = [f"{path}:{number}: {url} does not answer: {errors[url]}"
                for path, number, url in found if url in errors]
    for failure in failures:
        print(f"FAIL {failure}")
    if failures:
        return 1
    print(f"OK {len(found)} links in the chart and Python package files answer")
    return 0


if __name__ == "__main__":
    sys.exit(main())
