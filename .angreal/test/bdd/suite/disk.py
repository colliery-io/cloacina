"""Disk checks of the standing bring-up (CLOACINA-T-1316).

Before its image builds, the bring-up checks the free disk and prints the
size of the Docker build context. A full disk on a machine with live stacks
is an outage. Standard library only.
"""

from __future__ import annotations

import os
import re
import shutil

GIB = 1024 ** 3
# The free disk under which the bring-up builds no image, in GiB.
DEFAULT_FLOOR_GIB = 30


def free_bytes(path, usage=shutil.disk_usage):
    return usage(str(path)).free


def floor_problem(path, floor_gib, usage=shutil.disk_usage):
    """A message when the free disk of `path`'s volume is under `floor_gib`,
    else None."""
    free = free_bytes(path, usage)
    if free >= floor_gib * GIB:
        return None
    return (f"free disk is {free / GIB:.1f} GiB, under the floor of {floor_gib} GiB: "
            "no image is built. Free some space (for example `cargo clean`, "
            "`docker builder prune`), or set --disk-floor-gib.")


def _pattern(line):
    """A `.dockerignore` line as a regular expression of a path relative to
    the context root, `/`-separated. `**` is any number of folders, `*` and
    `?` stay inside one name."""
    text = line.strip().strip("/")
    if text.startswith("./"):
        text = text[2:]
    out = []
    i = 0
    while i < len(text):
        if text.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif text.startswith("**", i):
            out.append(".*")
            i += 2
        elif text[i] == "*":
            out.append("[^/]*")
            i += 1
        elif text[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(text[i]))
            i += 1
    return re.compile("".join(out) + r"\Z")


def read_ignore(path):
    """The rules of a `.dockerignore`: (regex, negated) in file order. An
    absent file has none."""
    rules = []
    try:
        with open(path, "r", encoding="utf-8") as handle:
            lines = handle.read().splitlines()
    except FileNotFoundError:
        return rules
    for line in lines:
        text = line.strip()
        if not text or text.startswith("#"):
            continue
        negated = text.startswith("!")
        if negated:
            text = text[1:]
        rules.append((_pattern(text), negated))
    return rules


def ignored(rel, rules):
    """Whether `rel` is left out: the last rule that matches it or one of its
    parent folders decides."""
    parts = rel.split("/")
    paths = ["/".join(parts[:i]) for i in range(1, len(parts) + 1)]
    out = False
    for regex, negated in rules:
        if any(regex.match(p) for p in paths):
            out = not negated
    return out


def context_size(root, ignore_file=None):
    """The bytes and the files of the build context `root`, with the rules of
    its `.dockerignore` (or `ignore_file`). A folder left out is not walked
    when no rule takes a path back with `!`."""
    root = os.path.abspath(str(root))
    rules = read_ignore(ignore_file or os.path.join(root, ".dockerignore"))
    can_prune = not any(negated for _, negated in rules)
    total = 0
    files = 0
    for here, dirs, names in os.walk(root):
        rel_here = os.path.relpath(here, root)
        prefix = "" if rel_here == "." else rel_here.replace(os.sep, "/") + "/"
        if can_prune:
            dirs[:] = [d for d in dirs if not ignored(prefix + d, rules)]
        for name in names:
            rel = prefix + name
            if ignored(rel, rules):
                continue
            try:
                total += os.lstat(os.path.join(here, name)).st_size
            except OSError:
                continue
            files += 1
    return total, files


def describe_context(root, ignore_file=None):
    total, files = context_size(root, ignore_file)
    return f"build context {root}: {total / GIB:.2f} GiB in {files} files (after .dockerignore)"
