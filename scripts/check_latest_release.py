#!/usr/bin/env python3
"""The release that GitHub marks as the latest is a core release
(CLOACINA-T-1615).

`releases/latest` of the repository is what a user and a tool read to find
the newest `cloacinactl`. The provider wave workflow made its release with no
`--latest=false`, so the wave `providers-v2026.12.1` took the mark, and it
has no `cloacinactl` archive.

The check fails when:

- a `gh release create` command of `.github/workflows/provider_release.yml`
  does not have `--latest=false`;
- with `--live`: the latest release of the repository is not a tag of the
  form `vX.Y.Z`.

    python3 scripts/check_latest_release.py          # the workflow only
    python3 scripts/check_latest_release.py --live   # and the repository

To put the mark back on a core release:

    gh release edit vX.Y.Z -R colliery-io/cloacina --latest

Standard library only. `--live` uses the network: a request that fails
gets more tries (scripts/fetch_retry.py).
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path
from typing import Callable

import fetch_retry

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = Path(".github") / "workflows" / "provider_release.yml"
LATEST_URL = "https://github.com/colliery-io/cloacina/releases/latest"
CORE_TAG = re.compile(r"v\d+\.\d+\.\d+")
CREATE = "gh release create"
NOT_LATEST = "--latest=false"


def latest_tag(url: str = LATEST_URL) -> str:
    """The tag of the latest release: GitHub redirects url to
    `.../releases/tag/<tag>`. Raises OSError when GitHub does not answer;
    `fetch_retry` gives the rule of the tries."""
    final = fetch_retry.fetch(url, limit=1).url
    if "/releases/tag/" not in final:
        raise OSError(f"{url} went to {final}, which is not a release")
    return final.rsplit("/releases/tag/", 1)[1]


def create_commands(text: str) -> list[tuple[int, str]]:
    """Each `gh release create` command of a workflow: (line, command). A
    command goes on while its lines end with a backslash."""
    found = []
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if CREATE not in line or line.lstrip().startswith("#"):
            continue
        command = [line.strip()]
        end = index
        while lines[end].rstrip().endswith("\\") and end + 1 < len(lines):
            end += 1
            command.append(lines[end].strip())
        found.append((index + 1, " ".join(part.rstrip("\\").strip() for part in command)))
    return found


def main(argv: list[str] | None = None, root: Path = ROOT,
         get: Callable[[], str] = latest_tag) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--live", action="store_true",
                        help="also read the latest release of the repository (network)")
    args = parser.parse_args(argv)

    failures = []
    commands = create_commands((root / WORKFLOW).read_text())
    if not commands:
        failures.append(f"{WORKFLOW}: no `{CREATE}` command; this check must know "
                        "how the wave release is made")
    for line, command in commands:
        if NOT_LATEST not in command.split():
            failures.append(f"{WORKFLOW}:{line}: `{CREATE}` has no {NOT_LATEST}; "
                            "the wave release takes the Latest mark")
    tag = None
    if args.live:
        try:
            tag = get()
        except OSError as error:
            failures.append(f"could not read the latest release: {error}")
        else:
            if not CORE_TAG.fullmatch(tag):
                failures.append(
                    f"the latest release of the repository is {tag}, not a vX.Y.Z "
                    "release. Put the mark back with: "
                    "gh release edit vX.Y.Z -R colliery-io/cloacina --latest")
    for failure in failures:
        print(f"FAIL {failure}")
    if failures:
        return 1
    print(f"OK {len(commands)} wave release command(s) with {NOT_LATEST}"
          + (f"; the latest release is {tag}" if tag else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main())
