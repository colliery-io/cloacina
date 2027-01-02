# Copyright 2024 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""Check the docs and the doc comments against the Simplified Technical English rules.

The rules and the terms are in the Kairos document CLOACINA-D-0020. This
script checks the rules that a program can check. It reads two sets of text:

- the pages of the in-scope folders of docs/src/content/docs/, with the
  baseline docs/ste-baseline.json;
- the doc comments (`///` and `//!`) of crates/*/src/, with the baseline
  docs/ste-baseline-source.json. The docstrings of the cloaca Python package
  are the doc comments of crates/cloacina-python/src/, so this set has them.

It compares the count of findings of each file with its baseline, and fails
when a file has more findings than its baseline, or fewer. A file that is not
in the baseline has a baseline of zero. A baseline that is too high lets new
findings in, so `--update` lowers it when findings go away.

Standard library only, so that CI can run it with any Python 3.9 or later:

    python3 .angreal/docs/ste_check.py                 # check against the baseline
    python3 .angreal/docs/ste_check.py --report PATH   # list each finding of a file or folder
    python3 .angreal/docs/ste_check.py --update        # write the baseline again
"""

import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PAGES = ROOT / "docs" / "src" / "content" / "docs"
BASELINE = ROOT / "docs" / "ste-baseline.json"
CRATES = ROOT / "crates"
SOURCE_BASELINE = ROOT / "docs" / "ste-baseline-source.json"

# Folders in scope, relative to PAGES. explanation/ is not in scope, and
# reference/api/ and the flag pages are generated (the flag pages from the
# help text of the commands: `angreal docs flags`).
SCOPE = ["tutorials", "how-to", "reference", "start", "embed", "service", "engine", "contributing"]
EXCLUDE = ["reference/api", "reference/server-flags.md", "reference/cloacinactl-flags.md",
           "reference/agent-flags.md", "reference/compiler-flags.md"]

MAX_SENTENCE_WORDS = 25
MAX_PARAGRAPH_SENTENCES = 6

# STE-V2/V3: the words of the "Do not write" column that a program can find
# without false hits. "token", "job", "step" and "worker" have correct uses,
# so a reviewer checks them.
BANNED_TERMS = {
    r"pipelines?": "workflow or execution",
    r"pipeline (?:execution|run)s?": "execution",
    r"workflow runs?": "execution",
    r"bundles?": "package",
    r"organi[sz]ations?": "tenant",
    r"(?<!verification )orgs?": "tenant",
    r"workspaces?": "tenant",
    r"control plane": "server",
    r"execution agents?": "agent",
    r"worker nodes?": "agent",
    r"reactive": "reactor or computation graph",
    r"PATs?": "API key",
    # A "builder key" is the key that signs the builds (CLOACINA-D-0029).
    r"builders?(?! keys?\b)": "compiler",
}
BANNED_RE = [(re.compile(r"\b" + p + r"\b", re.IGNORECASE if p != r"PATs?" else 0), use)
             for p, use in BANNED_TERMS.items()]

BE = r"(?:is|are|was|were|be|been|being|am)(?:\s+not)?"
IRREGULAR = (
    "built|chosen|done|drawn|driven|given|gone|held|hidden|kept|known|left|lost|made|"
    "meant|put|read|run|seen|sent|set|shown|split|spent|taken|thrown|told|understood|"
    "won|written|bound|brought|caught|found|got|gotten|laid|led|paid|said|sold|stuck|"
    "struck|thought|torn|worn|begun|broken|frozen|spoken|stolen|woken|rebuilt|rewritten"
)
PASSIVE_RE = re.compile(
    r"\b" + BE + r"\s+(?:\w+ly\s+)?(?:\w+ed|" + IRREGULAR + r")\b", re.IGNORECASE
)
# Words that end in -ing and are not gerunds or present participles.
NOT_GERUND = {
    "string", "strings", "thing", "things", "nothing", "something", "anything",
    "everything", "during", "bring", "ring", "king", "spring", "sing", "wing",
    "ping", "pending", "padding", "warning", "warnings", "morning", "evening",
    "ceiling", "sibling", "siblings", "setting", "settings", "heading", "headings",
    "binding", "bindings", "mapping", "mappings", "logging", "listing", "listings",
    "building", "meaning", "meanings", "routing", "timing", "timings", "tooling",
    "offering", "findings", "finding", "spring", "swing", "sling", "thing",
}
GERUND_RE = re.compile(r"\b[a-z]{3,}ing\b", re.IGNORECASE)

FENCE_RE = re.compile(r"^\s*(```|~~~)")
# A doc comment line: `///` or `//!`, not `////` (a plain comment).
DOC_COMMENT_RE = re.compile(r"^\s*//([/!])(?!/)\s?(.*)$")
INLINE_CODE_RE = re.compile(r"`[^`]*`")
LINK_RE = re.compile(r"!?\[([^\]]*)\]\([^)]*\)")
HTML_RE = re.compile(r"<[^>]+>")
LIST_RE = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+")
ABBREV_RE = re.compile(r"\b(?:e\.g|i\.e|etc|vs|cf|approx|no)\.", re.IGNORECASE)
SENTENCE_END_RE = re.compile(r"(?<=[.!?])\s+(?=[A-Z0-9\"'(*_])")


def in_scope(path):
    rel = path.relative_to(PAGES).as_posix()
    if any(rel == e or rel.startswith(e + "/") for e in EXCLUDE):
        return False
    top = rel.split("/", 1)[0]
    return top in SCOPE


def pages():
    for path in sorted(PAGES.rglob("*")):
        if path.suffix in (".md", ".mdx") and path.is_file() and in_scope(path):
            yield path


def sources():
    for path in sorted(CRATES.glob("*/src/**/*.rs")):
        if path.is_file():
            yield path


def doc_blocks(text):
    """Yield (line number of the first line, markdown) for each block of
    consecutive doc comment lines of one kind (`///` or `//!`)."""
    block, start, kind = [], 0, None
    for n, line in enumerate(text.splitlines(), 1):
        m = DOC_COMMENT_RE.match(line)
        if m and m.group(1) == kind:
            block.append(m.group(2))
            continue
        if block:
            yield start, "\n".join(block)
        block, start, kind = ([m.group(2)], n, m.group(1)) if m else ([], 0, None)
    if block:
        yield start, "\n".join(block)


def doc_paragraphs(text):
    """Yield (line number, text) for each prose paragraph of the doc comments
    of a Rust file. Code blocks in the doc comments are not prose."""
    for start, block in doc_blocks(text):
        for line, para in paragraphs(block, front_matter=False):
            yield start + line - 1, para


def paragraphs(text, front_matter=True):
    """Yield (line number, text) for each prose paragraph and list item."""
    lines = text.splitlines()
    i = 0
    # Front matter.
    if front_matter and lines and lines[0].strip() == "---":
        i = 1
        while i < len(lines) and lines[i].strip() != "---":
            i += 1
        i += 1
    in_fence = False
    current, start = [], 0

    def flush():
        if current:
            yield start, " ".join(current)

    while i < len(lines):
        line = lines[i]
        n = i + 1
        i += 1
        if FENCE_RE.match(line):
            yield from flush()
            current = []
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        stripped = line.strip()
        skip = (
            not stripped
            or stripped.startswith(("#", "|", ":::", "import ", "export ", "<", ">", "{/*"))
            or stripped.startswith("---")
        )
        if skip:
            yield from flush()
            current = []
            continue
        if LIST_RE.match(line):
            yield from flush()
            current, start = [LIST_RE.sub("", line).strip()], n
            continue
        if not current:
            start = n
        current.append(stripped)
    yield from flush()


def clean(text):
    text = INLINE_CODE_RE.sub("CODE", text)
    text = LINK_RE.sub(r"\1", text)
    text = HTML_RE.sub("", text)
    text = text.replace("**", "").replace("__", "")
    return text


def sentences(text):
    protected = ABBREV_RE.sub(lambda m: m.group(0).replace(".", "§"), text)
    for s in SENTENCE_END_RE.split(protected):
        s = s.replace("§", ".").strip()
        if s:
            yield s


def check_text(text, paras=paragraphs):
    """Return a list of (line, rule, message) findings for one page, or for
    the doc comments of one Rust file with paras=doc_paragraphs."""
    findings = []
    for line, para in paras(text):
        prose = clean(para)
        sents = list(sentences(prose))
        if len(sents) > MAX_PARAGRAPH_SENTENCES:
            findings.append((line, "STE-S4", f"paragraph of {len(sents)} sentences"))
        for s in sents:
            words = s.split()
            if len(words) > MAX_SENTENCE_WORDS:
                findings.append((line, "STE-S2", f"sentence of {len(words)} words: {s[:60]}..."))
            for m in PASSIVE_RE.finditer(s):
                findings.append((line, "STE-G1", f"passive: '{m.group(0)}'"))
            gerunds = [g for g in GERUND_RE.findall(s) if g.lower() not in NOT_GERUND]
            if len(gerunds) >= 2:
                findings.append((line, "STE-G4", f"gerunds: {', '.join(gerunds)}"))
        for rx, use in BANNED_RE:
            for m in rx.finditer(prose):
                findings.append((line, "STE-V2", f"'{m.group(0)}': use {use}"))
    return findings


def check_pages():
    return {p.relative_to(PAGES).as_posix(): check_text(p.read_text(encoding="utf-8"))
            for p in pages()}


def check_sources():
    return {p.relative_to(ROOT).as_posix():
            check_text(p.read_text(encoding="utf-8"), doc_paragraphs)
            for p in sources()}


# Each set: its name, its baseline, the folder that its keys are relative to,
# and the function that checks it.
SETS = [
    ("pages", BASELINE, PAGES, check_pages),
    ("source files", SOURCE_BASELINE, ROOT, check_sources),
]


def wanted_keys(paths):
    """Turn --report paths (files or folders) into (base, relative path)
    pairs. A path is relative to the repository, docs/src/content/docs/ or
    the current folder."""
    wanted = []
    for p in paths:
        p = Path(p)
        if p.is_absolute():
            full = p
        elif (ROOT / p).exists():
            full = ROOT / p
        elif (PAGES / p).exists():
            full = PAGES / p
        else:
            full = Path.cwd() / p
        full = full.resolve()
        base = PAGES if full == PAGES or PAGES in full.parents else ROOT
        wanted.append((base, full.relative_to(base).as_posix()))
    return wanted


def selected(base, rel, wanted):
    for wbase, wrel in wanted:
        if wbase == base and (wrel in (".", rel) or rel.startswith(wrel + "/")):
            return True
    return False


def compare(name, baseline_path, results):
    """Print the result of one set against its baseline. Return True when
    each file has the count of findings that its baseline gives."""
    counts = {rel: len(found) for rel, found in results.items() if found}
    baseline = (json.loads(baseline_path.read_text(encoding="utf-8"))
                if baseline_path.exists() else {})
    shown = baseline_path.relative_to(ROOT)
    worse = [(rel, n, baseline.get(rel, 0)) for rel, n in counts.items()
             if n > baseline.get(rel, 0)]
    better = [(rel, counts.get(rel, 0), n) for rel, n in baseline.items()
              if counts.get(rel, 0) < n]
    for rel, n, base in sorted(worse + better):
        print(f"{rel}: {n} findings, baseline {base}", file=sys.stderr)
    if worse:
        print(f"\nThese {name} have more STE findings than {shown} (CLOACINA-D-0020).\n"
              "List them with: python3 .angreal/docs/ste_check.py --report <file>\n",
              file=sys.stderr)
    if better:
        print(f"\nThese {name} have fewer STE findings than {shown}.\n"
              "Lower the baseline with: python3 .angreal/docs/ste_check.py --update\n",
              file=sys.stderr)
    if worse or better:
        return False
    print(f"STE check: {sum(counts.values())} findings in {len(counts)} {name}, "
          f"each one equal to the baseline.")
    return True


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--report", nargs="*", metavar="PATH",
                        help="list each finding of these files or folders (pages under "
                             "docs/src/content/docs/, or Rust files under crates/); "
                             "all files when empty")
    parser.add_argument("--update", action="store_true", help="write the baselines again")
    args = parser.parse_args(argv)

    results = [(name, path, base, check()) for name, path, base, check in SETS]

    if args.report is not None:
        wanted = wanted_keys(args.report)
        for _, _, base, found_by_file in results:
            for rel, found in found_by_file.items():
                if wanted and not selected(base, rel, wanted):
                    continue
                for line, rule, msg in found:
                    print(f"{rel}:{line}: {rule} {msg}")
        return 0

    if args.update:
        for name, path, _, found_by_file in results:
            counts = {rel: len(found) for rel, found in found_by_file.items() if found}
            path.write_text(json.dumps(dict(sorted(counts.items())), indent=2) + "\n",
                            encoding="utf-8")
            print(f"Wrote {path.relative_to(ROOT)}: {sum(counts.values())} findings "
                  f"in {len(counts)} {name}.")
        return 0

    ok = [compare(name, path, found_by_file) for name, path, _, found_by_file in results]
    return 0 if all(ok) else 1


if __name__ == "__main__":
    sys.exit(main())
