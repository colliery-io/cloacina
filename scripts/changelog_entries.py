"""The entry files of the changelog, `changelog.d/*.md` (CLOACINA-T-1689).

A pull request writes its changelog entry in a file of its own, so two open
pull requests do not change the same lines of `CHANGELOG.md`. An entry file
has the text that the entry would have under `## [Unreleased]`: a
`### <section>` heading, then the entry.

The release gate (`check_release_compat.py`) reads the entry files with the
Unreleased section. `angreal release bump` joins them into `CHANGELOG.md` and
removes them. Standard library only.
"""

from __future__ import annotations

import re

FOLDER = "changelog.d"
README = "README.md"

# The sections of a release, in the order of the changelog.
SECTIONS = (
    "Added",
    "Changed",
    "Changed (breaking)",
    "Deprecated",
    "Removed",
    "Fixed",
    "Security",
    "Upgrade notes",
)

_HEADING = re.compile(r"^###\s+(.+?)\s*$", re.MULTILINE)


def entry_names(names):
    """The entry files among the file names of the folder, in name order."""
    return sorted(n for n in names if n.endswith(".md") and n != README)


def split(body):
    """(text before the first `###` heading, [[title, text under it], ...])."""
    heads = list(_HEADING.finditer(body))
    if not heads:
        return body, []
    out = []
    for i, h in enumerate(heads):
        end = heads[i + 1].start() if i + 1 < len(heads) else len(body)
        out.append([h.group(1), body[h.end():end].lstrip("\n")])
    return body[: heads[0].start()], out


def problems(text):
    """What is wrong with the text of one entry file; empty when it is good."""
    before, sections = split(text)
    out = []
    if not sections:
        return ["no `### <section>` heading"]
    if before.strip():
        out.append("text before the first `### <section>` heading")
    for title, entry in sections:
        if title not in SECTIONS:
            out.append(f"`### {title}` is not a section of the changelog "
                       f"({', '.join(SECTIONS)})")
        elif not entry.strip():
            out.append(f"`### {title}` has no entry")
    return out


def _rank(title):
    return SECTIONS.index(title) if title in SECTIONS else len(SECTIONS)


def join(body, entries):
    """The body of a changelog section with the entry files added.

    `entries` is [(file name, text)]. Each entry goes to the end of its
    section, in the order given. A section that the body does not have is
    added at its place in `SECTIONS`.
    """
    before, sections = split(body)
    for _name, text in entries:
        for title, entry in split(text)[1]:
            entry = entry.strip("\n")
            if not entry.strip():
                continue
            found = next((s for s in sections if s[0] == title), None)
            if found is None:
                at = next((i for i, s in enumerate(sections) if _rank(s[0]) > _rank(title)),
                          len(sections))
                found = [title, ""]
                sections.insert(at, found)
            kept = found[1].rstrip()
            found[1] = (kept + "\n" if kept else "") + entry + "\n\n"
    return before + "".join(f"### {title}\n\n{text}" for title, text in sections)
