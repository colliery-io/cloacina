#!/usr/bin/env python3
"""Refuse new allow(dead_code) that hide dead code (CLOACINA-T-1461).

CLOACINA-T-1428 removed the dead code and the stale allows. Each allow that
is left in crates/ has a reason. This check keeps it so. It finds two kinds
of allow in the Rust files of crates/:

  module  a module-wide `#![allow(dead_code)]`. It hides all the dead code
          of a module.
  bare    an item `#[allow(dead_code)]` with no reason: no `//` comment at
          the end of its line, and no `//` comment on the line above. A doc
          comment (`///`) is not a reason.

scripts/dead_code_allowlist.json gives the number of each kind in each file
that has them now. The check fails when a file has more than the allow-list
gives.

    python3 scripts/check_dead_code_allows.py           # check
    python3 scripts/check_dead_code_allows.py --update  # write the allow-list again

Standard library only. The files are the files that git tracks, and the
files that git does not ignore.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ALLOWLIST = Path("scripts") / "dead_code_allowlist.json"
FOLDER = "crates"
KINDS = ("module", "bare")
# `#[allow(dead_code)]`, `#![allow(unused, dead_code)]` and
# `#[cfg_attr(test, allow(dead_code))]`. Group 1 is `!` for a module.
ALLOW = re.compile(r"#\s*(!?)\s*\[\s*(?:allow|cfg_attr)\b[^\]]*\bdead_code\b")
# A `//` comment with text, not a doc comment (`///` or `//!`).
REASON = re.compile(r"(?<![/:])//(?![/!])\s*\S")


def list_files(root: Path) -> list[str]:
    """The paths, relative to root, of the Rust files in FOLDER."""
    out = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others",
         "--exclude-standard", "--", FOLDER],
        check=True, capture_output=True,
    )
    paths = {p.decode() for p in out.stdout.split(b"\0") if p}
    return sorted(p for p in paths
                  if p.endswith(".rs") and (root / p).is_file())


def is_comment(line: str) -> bool:
    """True when the line is a `//` comment with text, not a doc comment."""
    stripped = line.lstrip()
    return stripped.startswith("//") and bool(REASON.match(stripped))


def find_allows(text: str) -> list[tuple[int, str]]:
    """The line number and kind of each module or bare allow."""
    found = []
    lines = text.splitlines()
    for index, line in enumerate(lines):
        match = ALLOW.search(line)
        if not match:
            continue
        if match.group(1):
            found.append((index + 1, "module"))
            continue
        same_line = REASON.search(line, match.end())
        above = index > 0 and is_comment(lines[index - 1])
        if not same_line and not above:
            found.append((index + 1, "bare"))
    return found


def count_allows(root: Path) -> dict[str, dict[str, int]]:
    """The number of each kind of allow of each file that has one."""
    counts = {}
    for path in list_files(root):
        text = (root / path).read_text(encoding="utf-8", errors="replace")
        kinds = [kind for _, kind in find_allows(text)]
        found = {k: kinds.count(k) for k in KINDS if kinds.count(k)}
        if found:
            counts[path] = found
    return counts


def read_allowlist(root: Path) -> dict[str, dict[str, int]]:
    path = root / ALLOWLIST
    if not path.exists():
        return {}
    return json.loads(path.read_text())


def write_allowlist(root: Path, counts: dict[str, dict[str, int]]) -> None:
    text = json.dumps(dict(sorted(counts.items())), indent=2) + "\n"
    (root / ALLOWLIST).write_text(text)


def total(counts: dict[str, dict[str, int]], kind: str) -> int:
    return sum(found.get(kind, 0) for found in counts.values())


def check(root: Path) -> int:
    """Print each file over its allow-list count. Return the exit code."""
    allowed = read_allowlist(root)
    counts = count_allows(root)
    over = {}
    under = []
    for path in sorted(set(counts) | set(allowed)):
        for kind in KINDS:
            found = counts.get(path, {}).get(kind, 0)
            limit = allowed.get(path, {}).get(kind, 0)
            if found > limit:
                over.setdefault(path, []).append((kind, found, limit))
            elif found < limit:
                under.append(path)
    if over:
        print("New allow(dead_code). Remove the dead code. If the item must "
              "stay, put #[allow(dead_code)] on the item, not on the module, "
              "with a // comment that gives the reason, on the same line or "
              "the line above:")
        for path, rows in over.items():
            for kind, found, limit in rows:
                print(f"  {path}: {found} {kind} (allowed {limit})")
        for path in over:
            text = (root / path).read_text(encoding="utf-8", errors="replace")
            for number, kind in find_allows(text):
                print(f"  {path}:{number}: {kind}")
        return 1
    if under:
        print("Fewer allows than the allow-list gives in:")
        for path in sorted(set(under)):
            print(f"  {path}")
        print("Lower it with: python3 scripts/check_dead_code_allows.py "
              "--update")
    print(f"allow(dead_code): {total(counts, 'module')} module-wide and "
          f"{total(counts, 'bare')} with no reason, none new.")
    return 0


def main(argv: list[str] | None = None, root: Path = ROOT) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--update", action="store_true",
                        help="write the allow-list from the current files")
    args = parser.parse_args(argv)
    if args.update:
        counts = count_allows(root)
        write_allowlist(root, counts)
        print(f"Wrote {ALLOWLIST}: {total(counts, 'module')} module-wide and "
              f"{total(counts, 'bare')} with no reason, in {len(counts)} "
              "files.")
        return 0
    return check(root)


if __name__ == "__main__":
    sys.exit(main())
