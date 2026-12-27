#!/usr/bin/env python3
"""Refuse new old Metis codes in source (CLOACINA-T-1460).

The old Metis codes (CLOACI- with T, I, A or S, a dash and a number) do not
resolve in Kairos. CLOACINA-T-1429 rewrote them. The codes that are left are
text that code, tests or packages use. scripts/old_codes_allowlist.json gives
the number of codes of each such file.

The check fails when a file has more codes than the allow-list gives. It
also fails when a file has fewer (CLOACINA-T-1649): a count that is too
high lets a new code in. `--update` writes the allow-list again.

    python3 scripts/check_old_codes.py           # check against the allow-list
    python3 scripts/check_old_codes.py --update  # write the allow-list again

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
ALLOWLIST = Path("scripts") / "old_codes_allowlist.json"
FOLDERS = ("crates", "providers", "examples", ".angreal", "scripts", "docs")
OLD_CODE = re.compile(rb"CLOACI-[TIAS]-[0-9]+")


def list_files(root: Path) -> list[str]:
    """The paths, relative to root, of the files in FOLDERS."""
    out = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others",
         "--exclude-standard", "--", *FOLDERS],
        check=True, capture_output=True,
    )
    paths = {p.decode() for p in out.stdout.split(b"\0") if p}
    return sorted(p for p in paths if (root / p).is_file())


def count_codes(root: Path) -> dict[str, int]:
    """The number of old codes of each file that has one."""
    counts = {}
    for path in list_files(root):
        found = len(OLD_CODE.findall((root / path).read_bytes()))
        if found:
            counts[path] = found
    return counts


def read_allowlist(root: Path) -> dict[str, int]:
    path = root / ALLOWLIST
    if not path.exists():
        return {}
    return json.loads(path.read_text())


def write_allowlist(root: Path, counts: dict[str, int]) -> None:
    text = json.dumps(dict(sorted(counts.items())), indent=2) + "\n"
    (root / ALLOWLIST).write_text(text)


def check(root: Path) -> int:
    """Print each file over its allow-list count. Return the exit code."""
    allowed = read_allowlist(root)
    counts = count_codes(root)
    over = {p: n for p, n in counts.items() if n > allowed.get(p, 0)}
    if over:
        print("New old Metis codes. Use the current Kairos code:")
        for path, found in sorted(over.items()):
            print(f"  {path}: {found} (allowed {allowed.get(path, 0)})")
        for path in sorted(over):
            data = (root / path).read_bytes()
            for number, line in enumerate(data.splitlines(), 1):
                for code in OLD_CODE.findall(line):
                    print(f"  {path}:{number}: {code.decode()}")
        return 1
    under = {p: n for p, n in allowed.items() if counts.get(p, 0) < n}
    if under:
        print("Fewer old codes than the allow-list gives:")
        for path, n in sorted(under.items()):
            print(f"  {path}: {counts.get(path, 0)} (allowed {n})")
        print("Lower it with: python3 scripts/check_old_codes.py --update")
        return 1
    print(f"Old Metis codes: {sum(counts.values())} in {len(counts)} files, "
          "none new.")
    return 0


def main(argv: list[str] | None = None, root: Path = ROOT) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--update", action="store_true",
                        help="write the allow-list from the current files")
    args = parser.parse_args(argv)
    if args.update:
        counts = count_codes(root)
        write_allowlist(root, counts)
        print(f"Wrote {ALLOWLIST}: {sum(counts.values())} codes "
              f"in {len(counts)} files.")
        return 0
    return check(root)


if __name__ == "__main__":
    sys.exit(main())
