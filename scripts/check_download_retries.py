#!/usr/bin/env python3
"""Each `curl` of CI that reads an outside address tries again (CLOACINA-T-1695,
CLOACINA-T-1700).

A download with one request fails its job on one short fault of the other
side, and a job of the merge queue then costs a full run. The check reads
each workflow, each action, each CI script and each Dockerfile (an image
build is a job of CI), and fails on a `curl` command that:

- reads an outside address and has no `--retry`;
- has `--retry-all-errors` and writes to a pipe. A new try after the first
  bytes writes those bytes a second time, so such a download writes to a
  file (`-o`, `-O`).

A `curl` that reads a server of the job itself (`localhost`, `127.0.0.1`,
or one of LOCAL) needs no `--retry`: a wait loop around it does that work.

A comment line is not a command, and `curl` in the package list of an
install command (`apt-get install ... curl`) is not a download.

    python3 scripts/check_download_retries.py

Standard library only, and no network.
"""

from __future__ import annotations

import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# Where CI keeps its commands.
PLACES = (".github/workflows/*.yml", ".github/actions/*/action.yml",
          ".github/scripts/*", "ci/images/*.sh")
# What a `curl` of a server that the job itself started names.
LOCAL = ("localhost", "127.0.0.1", "${API}", "$CLOACINA_SERVER_URL", '"$@"')

_CURL = re.compile(r"(?<![\w./-])curl\s")
_END = re.compile(r"\s\|\s|\|\||&&|;")
_TO_FILE = re.compile(r"\s(?:--output|--remote-name|-[A-Za-z]*[oO])(?=\s)")
_RETRY = re.compile(r"\s--retry\s+\d")
# A package manager that installs: what follows is a list of package names.
_INSTALL = re.compile(r"\b(?:apt-get|apt|dnf|microdnf|yum)\b[^|;&]*\binstall\b[^|;&]*$"
                      r"|\bapk\b[^|;&]*\badd\b[^|;&]*$")
# Folders that hold no file of the repository.
_SKIP = {".git", "target", "node_modules", ".venv"}


def commands(text: str) -> list[tuple[int, str]]:
    """(line number, command) for each command of `text`: a line and the
    lines that go on from it after a `\\`. Comment lines are left out."""
    out: list[tuple[int, str]] = []
    start, parts = 0, []
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith("#"):
            continue
        if not parts:
            start = number
        go_on = line.rstrip().endswith("\\")
        parts.append(line.rstrip().rstrip("\\").strip())
        if not go_on:
            out.append((start, " ".join(parts)))
            parts = []
    if parts:
        out.append((start, " ".join(parts)))
    return out


def curls(command: str) -> list[str]:
    """Each `curl` call of one command, up to its pipe or the next command."""
    out = []
    for match in _CURL.finditer(command):
        if _INSTALL.search(command[: match.start()]):
            continue
        rest = command[match.start():]
        end = _END.search(rest)
        out.append(rest[: end.start()] if end else rest)
    return out


def fault(curl: str) -> str | None:
    """What is wrong with one `curl` call, or None."""
    padded = curl + " "
    if "--retry-all-errors" in curl and not _TO_FILE.search(padded):
        return ("`--retry-all-errors` with the output in a pipe: write to a file "
                "(`-o`), or use `--retry` alone")
    if any(name in curl for name in LOCAL):
        return None
    if not _RETRY.search(padded):
        return ("no `--retry`: add `--retry 5 --retry-all-errors --retry-connrefused` "
                "and write to a file (`-o`)")
    return None


def faults(files: dict[str, str]) -> list[str]:
    """One line for each bad `curl` of `files` (path -> text)."""
    out = []
    for path in sorted(files):
        for number, command in commands(files[path]):
            for curl in curls(command):
                problem = fault(curl)
                if problem:
                    out.append(f"{path}:{number}: {problem}")
    return out


def dockerfiles(root: Path) -> list[Path]:
    """Each Dockerfile of the repository: `Dockerfile`, `Dockerfile.<name>`
    and `<name>.Dockerfile`."""
    out = []
    for folder, folders, names in os.walk(root):
        folders[:] = [name for name in folders if name not in _SKIP]
        out += [Path(folder) / name for name in names
                if name == "Dockerfile" or name.startswith("Dockerfile.") or name.endswith(".Dockerfile")]
    return sorted(out)


def main(root: Path = ROOT) -> int:
    paths = [path for place in PLACES for path in sorted(root.glob(place)) if path.is_file()]
    files = {str(path.relative_to(root)): path.read_text() for path in paths + dockerfiles(root)}
    bad = faults(files)
    for line in bad:
        print(f"FAIL {line}")
    if bad:
        return 1
    count = sum(len(curls(command)) for text in files.values() for _n, command in commands(text))
    print(f"OK {count} curl commands in {len(files)} files: each one of an outside address tries again")
    return 0


if __name__ == "__main__":
    sys.exit(main())
