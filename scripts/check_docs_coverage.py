#!/usr/bin/env python3
# Copyright 2026 Cloacina Contributors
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

"""Docs coverage check (CLOACINA-T-1275).

Three lists in the docs are hand-written. This check keeps them complete:

1. Each environment variable that the Rust code reads has a row in
   reference/environment-variables.md (or reference/python-environment-
   variables.md), or appears in a flag page (reference/*flags*.md).
2. Each audit action has a row in how-to/service/security/audit-record.md.
3. Each error code that the server sends in the ApiError envelope has a row
   in reference/api-error-envelope.md.

The check reads the code under crates/ with regular expressions. It skips
test code: files under a tests/ folder, *_tests.rs and tests.rs files, and
items under #[cfg(test)]. An entry of ENV_ALLOWLIST that matches no
variable is also a failure.

Standard library only. Run: python3 scripts/check_docs_coverage.py
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES = ROOT / "crates"
DOCS = ROOT / "docs" / "src" / "content" / "docs"

ENV_PAGES_GLOBS = ["reference/*environment-variables.md", "reference/*flags*.md"]
AUDIT_PAGE = DOCS / "how-to" / "service" / "security" / "audit-record.md"
ERROR_PAGE = DOCS / "reference" / "api-error-envelope.md"

# Variables that the code reads but that are not for users. A name that ends
# in "*" is a prefix. Keep this list short; give each entry a reason.
ENV_ALLOWLIST = {
    "CARGO_*": "set by Cargo for a build script, a proc macro or a build child",
    "DEP_*": "set by Cargo from the links key of a dependency (build script)",
    "PYO3_PYTHON": "PyO3 build setting, read by cloacina-build at build time",
    "NO_COLOR": "common convention (no-color.org), not a Cloacina setting",
    "CLOACINA_EMBEDDED_UI_SKIP_NPM": "build script of cloacina-server, for contributors",
    "CLOACINA_AGENT_WORKER_RESULT_FD": "set by the agent for its own worker child",
    "AWS_ENDPOINT_URL": "cloacina-testing test-support helper: the AWS emulator address for tests",
}

# Rust code that reads a variable. Group 1 is a string literal or a constant.
ARG = r'(?:"([A-Za-z_][A-Za-z0-9_]*)"|([A-Z][A-Z0-9_]*)(?![A-Za-z0-9_(]))'
ENV_READ_PATTERNS = [
    re.compile(r"env::var(?:_os)?\(\s*&?" + ARG),
    # helpers that take the name: env_parse, env_nonempty, ...
    re.compile(r"\benv_[a-z_]+\(\s*" + ARG),
    # clap: #[arg(..., env = "NAME")]
    re.compile(r"\benv\s*=\s*" + ARG),
]
# Any CLOACINA_ string literal in non-test code: it catches the reads through
# a lookup closure or a local helper (get("..."), num("...")).
CLOACINA_LITERAL = re.compile(r'"(CLOACINA_[A-Z0-9_]*[A-Z0-9])"')

CONST_STR = re.compile(r'\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&(?:\'static\s+)?str\s*=\s*"([^"]*)"')


# #[cfg(test)], #[cfg(all(test, unix))]; not #[cfg(not(test))]
CFG_TEST = re.compile(r"#\[cfg\((?![^\]]*not\()[^\]]*\btest\b[^\]]*\)\]")


def strip_test_items(text):
    """Remove each item under a test cfg (a mod block, a fn, a use)."""
    out = []
    i = 0
    while True:
        m = CFG_TEST.search(text, i)
        if m is None:
            out.append(text[i:])
            break
        j = m.start()
        out.append(text[i:j])
        k = m.end()
        # the item ends at the first ';' or at the end of its first block
        end = k
        while end < len(text) and text[end] not in "{;":
            end += 1
        if end >= len(text):
            break
        if text[end] == ";":
            i = end + 1
        else:
            i = skip_block(text, end)
    return "".join(out)


def skip_block(text, i):
    """Index after the block that starts at text[i] == '{'. Skips strings,
    chars and comments."""
    depth = 0
    n = len(text)
    while i < n:
        c = text[i]
        if c == "/" and text.startswith("//", i):
            nl = text.find("\n", i)
            i = n if nl < 0 else nl + 1
            continue
        if c == "/" and text.startswith("/*", i):
            e = text.find("*/", i + 2)
            i = n if e < 0 else e + 2
            continue
        if c == "r" and re.match(r'r#*"', text[i:i + 8]) and not (
            i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")
        ):
            m = re.match(r'r(#*)"', text[i:])
            close = '"' + m.group(1)
            e = text.find(close, i + len(m.group(0)))
            i = n if e < 0 else e + len(close)
            continue
        if c == '"':
            i += 1
            while i < n and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
            i += 1
            continue
        if c == "'":
            if i + 2 < n and text[i + 1] == "\\":
                e = text.find("'", i + 2)
                i = n if e < 0 else e + 1
                continue
            if i + 2 < n and text[i + 2] == "'":
                i += 3
                continue
            i += 1  # a lifetime
            continue
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1
    return n


def is_test_path(path):
    parts = path.relative_to(CRATES).parts
    if "tests" in parts or "benches" in parts or "examples" in parts:
        return True
    return path.name == "tests.rs" or path.name.endswith("_tests.rs")


def rust_sources(base=CRATES):
    """(path, text without test items) for each non-test .rs file."""
    for path in sorted(base.rglob("*.rs")):
        if "target" in path.relative_to(CRATES).parts or is_test_path(path):
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        yield path, strip_test_items(text)


def all_consts(sources):
    consts = {}
    for _, text in sources:
        for name, value in CONST_STR.findall(text):
            consts.setdefault(name, value)
    return consts


def rel(path):
    return path.relative_to(ROOT).as_posix()


def resolve(literal, ident, consts, where, unresolved):
    if literal:
        return literal
    if ident in consts:
        return consts[ident]
    unresolved.append(f"{where}: cannot resolve the constant {ident}")
    return None


def allowlisted(name):
    for entry in ENV_ALLOWLIST:
        if entry.endswith("*") and name.startswith(entry[:-1]):
            return True
        if name == entry:
            return True
    return False


def word_in(name, text):
    return re.search(r"(?<![A-Za-z0-9_])" + re.escape(name) + r"(?![A-Za-z0-9_])", text) is not None


def first_cell_names(text):
    """The `names` in the first cell of each table row. A cell can name more
    than one: | `a`, `b` | ... |"""
    names = set()
    for line in text.splitlines():
        if line.startswith("|"):
            cell = line[1:].split("|", 1)[0]
            names.update(re.findall(r"`([^`]+)`", cell))
    return names


def table_row(name, text):
    return name in first_cell_names(text)


def check_env(sources, consts):
    found = {}  # name -> first file
    unresolved = []
    for path, text in sources:
        for pat in ENV_READ_PATTERNS:
            for m in pat.finditer(text):
                name = resolve(m.group(1), m.group(2), consts, rel(path), unresolved)
                if name:
                    found.setdefault(name, rel(path))
        for name in CLOACINA_LITERAL.findall(text):
            found.setdefault(name, rel(path))
    pages = []
    for g in ENV_PAGES_GLOBS:
        pages += sorted(DOCS.glob(g))
    docs_text = "\n".join(p.read_text(encoding="utf-8") for p in pages)
    page_names = ", ".join(rel(p) for p in pages)
    errors = [f"env: {u}" for u in unresolved]
    for name in sorted(found):
        if allowlisted(name) or word_in(name, docs_text):
            continue
        errors.append(
            f"env: {name} (read in {found[name]}) is in none of: {page_names}"
        )
    for entry in sorted(ENV_ALLOWLIST):
        prefix = entry[:-1] if entry.endswith("*") else None
        if not any(n.startswith(prefix) if prefix else n == entry for n in found):
            errors.append(f"env: allowlist entry {entry} matches no variable; remove it")
    return len(found), errors


AUDIT_ACTION_FN = re.compile(r'\baction\(\s*"([a-z_]+\.[a-z_]+)"')
AUDIT_ACTION_CONST = re.compile(r'\bconst\s+ACTION_[A-Z0-9_]+\s*:\s*&(?:\'static\s+)?str\s*=\s*"([a-z_]+\.[a-z_]+)"')


def check_audit(sources):
    found = {}
    for path, text in sources:
        for pat in (AUDIT_ACTION_FN, AUDIT_ACTION_CONST):
            for name in pat.findall(text):
                found.setdefault(name, rel(path))
    doc = AUDIT_PAGE.read_text(encoding="utf-8")
    errors = [
        f"audit: action {name} (in {found[name]}) has no row in {rel(AUDIT_PAGE)}"
        for name in sorted(found)
        if not table_row(name, doc)
    ]
    return len(found), errors


CODE = r'(?:"([a-z][a-z0-9_]*)"|([A-Z][A-Z0-9_]*)(?![A-Za-z0-9_(]))'
ERROR_CODE_PATTERNS = [
    # ApiError::bad_request("code", ...) and the other status helpers
    re.compile(r"ApiError::(?:bad_request|not_found|forbidden|conflict)\(\s*" + CODE),
    # ApiError::new(status, "code", ...); Self::new(StatusCode::X, "code", ...)
    re.compile(r"(?:ApiError|Self)::new\(\s*[A-Za-z_:]+\s*,\s*" + CODE),
    # (StatusCode::X, "code", message) tuples that feed ApiError::new
    re.compile(r"\(\s*StatusCode::[A-Z_]+\s*,\s*" + CODE),
    # admin_error_response(tenant, "code", ...)
    re.compile(r"admin_error_response\(\s*[^,()]+,\s*" + CODE),
]


def check_errors(sources, consts):
    server = [CRATES / crate / "src" for crate in ("cloacina-server", "cloacina-server-fleet")]
    found = {}
    unresolved = []
    for path, text in sources:
        if not any(folder in path.parents for folder in server):
            continue
        for pat in ERROR_CODE_PATTERNS:
            for m in pat.finditer(text):
                code = resolve(m.group(1), m.group(2), consts, rel(path), unresolved)
                if code:
                    found.setdefault(code, rel(path))
    doc = ERROR_PAGE.read_text(encoding="utf-8")
    errors = [f"errors: {u}" for u in unresolved]
    errors += [
        f"errors: code {code} (sent in {found[code]}) has no row in {rel(ERROR_PAGE)}"
        for code in sorted(found)
        if not table_row(code, doc)
    ]
    return len(found), errors


def main():
    sources = list(rust_sources())
    consts = all_consts(sources)
    n_env, env_errors = check_env(sources, consts)
    n_audit, audit_errors = check_audit(sources)
    n_codes, code_errors = check_errors(sources, consts)
    errors = env_errors + audit_errors + code_errors
    for e in errors:
        print(e)
    summary = (
        f"{n_env} environment variables, {n_audit} audit actions, "
        f"{n_codes} error codes"
    )
    if errors:
        print(f"docs coverage: FAIL, {len(errors)} gaps ({summary})")
        return 1
    print(f"docs coverage: OK ({summary})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
