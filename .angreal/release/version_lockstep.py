"""
Single source of version truth for Cloacina CORE (COLLIERY-I-0133).

Standalone (no `angreal` import) so the pre-commit hook / CI can run it directly
with `python .angreal/release/version_lockstep.py check` and get readable output — the
angreal task runner swallows task stdout, so the guard lives here and
`versions.py` is a thin wrapper.

Canonical version = `[workspace.package] version` in the root Cargo.toml.
Every other CORE touchpoint inherits it (Rust `{ workspace = true }`) or is
rewritten from it. Providers under `examples/` are independently versioned by
design (ADR CLOACINA-A-0010 / COLLIERY-I-0133 D-6) and are deliberately NOT touched or checked.
"""

import re
import sys
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parents[2]

sys.path.insert(0, str(PROJECT_ROOT / "scripts"))
import changelog_entries  # noqa: E402

_SEMVER = re.compile(r"^\d+\.\d+\.\d+$")

_JSON_FILES = [
    ("npm · typescript client", "clients/typescript/package.json"),
    ("npm · ui", "ui/package.json"),
    ("npm · ui harness", "ui/harness/package.json"),
    # info.version is the first `"version":` key in the emitted spec; the
    # count=1 substitution below relies on that. Missed at 0.11.0 AND 0.11.1
    # (spec-drift + sdk-version gates both failed on it) — hence a touchpoint.
    ("openapi · spec info.version", "docs/public/openapi.json"),
]
_PY_PYPROJECT = ("python · client pyproject", "clients/python/pyproject.toml")
_PY_INIT = ("python · client __init__", "clients/python/src/cloacina_client/__init__.py")
_SCAFFOLD = ("scaffold · CLOACINA_CRATE_VERSION", "crates/cloacinactl/src/nouns/package/new.rs")
# The Leptos UI crate (COLLIERY-I-0140) — detached from the workspace, so it
# does not inherit [workspace.package] and needs its own pin.
_UI_CRATE = ("cargo · cloacina-ui crate", "ui/Cargo.toml")

# Fixtures that must build against the crates of the LAST PUBLISHED release:
# the Helm chart and Build Jobs e2e lanes fetch them from crates.io and accept
# "compiled, describe refused the older interface" (`rust_built` in
# scripts/build_jobs_e2e.py). A bump must not move them: the new minor is not
# on crates.io until its release, so the fetch fails at once (found on the
# 0.14.0 PR to main). Move their pins by hand after a release publishes.
_PUBLISHED_PIN_FIXTURES = frozenset({
    "examples/fixtures/helm-e2e-fetch-rust/Cargo.toml",
    "examples/fixtures/build-jobs-sources-rust/Cargo.toml",
})


def _example_manifests():
    """Every example Cargo.toml pinning a cloacina crate by MINOR version.
    Packaged examples ship crates.io VERSION deps (the COLLIERY-I-0137 standard); at a
    minor bump every host-side crate moves together, so a stale example pin
    resolves the OLD crates.io release against the NEW host and fails the
    plugin-ABI handshake (seen as `bincode wire error` at load, 0.10→0.11).
    The fixtures of `_PUBLISHED_PIN_FIXTURES` are left out."""
    import pathlib
    return sorted(
        rel
        for pp in pathlib.Path(PROJECT_ROOT, "examples").rglob("Cargo.toml")
        if "target" not in pp.parts
        and (rel := str(pp.relative_to(PROJECT_ROOT))) not in _PUBLISHED_PIN_FIXTURES
        and re.search(r'^cloacina[\w-]*\s*=\s*(?:"|\{[^}]*version\s*=\s*")', pp.read_text(), re.MULTILINE)
    )

# `(?!-provider)`: provider crates release on their own cadence (CLOACINA-T-0872) and
# their pins must NOT track the core version.
_EXAMPLE_PIN = re.compile(r'^(cloacina(?!-provider)[\w-]*\s*=\s*(?:"|\{[^}]*?version\s*=\s*"))(\d+\.\d+)(")', re.MULTILINE)
# Helm chart appVersion = which app image tag `helm install` runs by default.
# These drifted four minors behind before being added here (found during 0.10.0
# release prep: server/agent said 0.6.1, ui 0.7.0 — a fresh chart install would
# have deployed the wrong image). The chart's own `version:` is deliberately
# independent semver and NOT checked.
_HELM_CHARTS = [
    ("helm · cloacina-server appVersion", "charts/cloacina-server/Chart.yaml"),
    ("helm · cloacina-agent appVersion", "charts/cloacina-agent/Chart.yaml"),
    # (charts/cloacina-ui retired in CLOACINA-T-0940 — UI ships embedded in the server.)
]

# The compose files pin the three images to the release (CLOACINA-T-1605).
# They said `:latest` for many releases, with a comment that the versioned
# images were not published. Each image line must hold the version: a tag
# such as `latest` is drift too. The docs page shows the text of the two
# files, and `angreal test e2e compose` starts them and compares the page
# with them, so the page moves with the files.
_COMPOSE_FILES = [
    "deploy/docker-compose/cloacina.yml",
    "deploy/docker-compose/cloacina-agent.yml",
    "docs/src/content/docs/how-to/service/run-with-docker-compose.md",
]
_COMPOSE_IMAGE_TAG = re.compile(r'(ghcr\.io/colliery-io/cloacina-(?:server|compiler|agent):)(\w[\w.-]*\w)')

# Docs carry user-facing pins too (CLOACINA-T-0940: every doc pin sat at 0.10 straight
# through the 0.11 release because nothing swept them). Three shapes tracked
# across docs/src/content/docs (reference/api is generated and excluded):
# minor-form crate pins (`cloacina = "0.11"`), the tags of the three images
# (server, compiler and agent: CLOACINA-T-1627), and the installer's
# `--version vX.Y.Z` example.
def _doc_files():
    import pathlib
    root = pathlib.Path(PROJECT_ROOT, "docs", "src", "content", "docs")
    return sorted(
        str(pp.relative_to(PROJECT_ROOT))
        for pp in root.rglob("*.md*")
        if pp.suffix in (".md", ".mdx")
        and pp.relative_to(root).parts[:2] != ("reference", "api")
    )

_DOC_CRATE_PIN = re.compile(r'(cloacina(?!-provider)[\w-]*\s*=\s*(?:"|\{[^}\n]*?version\s*=\s*"))(\d+\.\d+)(")')
_DOC_IMAGE_TAG = re.compile(r'(ghcr\.io/[\w./-]*cloacina-(?:server|compiler|agent):)(\d+\.\d+\.\d+)')
# Image tags in the docs that must stay at an old version: (file, image
# reference) and the reason. The check does not read them and a bump does not
# move them.
_DOC_IMAGE_TAGS_THAT_STAY = {
    (
        "docs/src/content/docs/how-to/service/deploying-to-kubernetes.md",
        "ghcr.io/colliery-io/cloacina-agent:0.13.0",
    ): "the upgrade note from 0.12 to 0.13.0 names the agent image of 0.13.0",
}


def _doc_image_tags(rel: str, text: str):
    """Each image tag of a docs file that follows the version."""
    return [
        mm for mm in _DOC_IMAGE_TAG.finditer(text)
        if (rel, mm.group(0)) not in _DOC_IMAGE_TAGS_THAT_STAY
    ]
_DOC_INSTALLER = re.compile(r'(--version v)(\d+\.\d+\.\d+)')


def _read(rel: str) -> str:
    return (PROJECT_ROOT / rel).read_text()


def _write(rel: str, text: str) -> None:
    (PROJECT_ROOT / rel).write_text(text)


def _minor(v: str) -> str:
    p = v.split(".")
    return f"{p[0]}.{p[1]}"


def source_version() -> str:
    """The canonical version: `version` under `[workspace.package]`."""
    text = _read("Cargo.toml")
    m = re.search(r"\[workspace\.package\][^\[]*?\bversion\s*=\s*\"([^\"]+)\"", text, re.DOTALL)
    if not m:
        raise SystemExit("version-lockstep: no [workspace.package] version in root Cargo.toml")
    return m.group(1)


def found_versions(source: str):
    """(label, found, expected) for every core touchpoint."""
    out = []
    cargo = _read("Cargo.toml")
    for m in re.finditer(
        r"^(cloacina[\w-]*)\s*=\s*\{\s*version\s*=\s*\"([^\"]+)\"[^}]*path\s*=\s*\"crates/",
        cargo,
        re.MULTILINE,
    ):
        out.append((f"Cargo · {m.group(1)} dep pin", m.group(2), source))
    for label, rel in _JSON_FILES:
        m = re.search(r'"version"\s*:\s*"([^"]+)"', _read(rel))
        out.append((label, m.group(1) if m else "<missing>", source))
    m = re.search(r'^version\s*=\s*"([^"]+)"', _read(_PY_PYPROJECT[1]), re.MULTILINE)
    out.append((_PY_PYPROJECT[0], m.group(1) if m else "<missing>", source))
    m = re.search(r'__version__\s*=\s*"([^"]+)"', _read(_PY_INIT[1]))
    out.append((_PY_INIT[0], m.group(1) if m else "<missing>", source))
    m = re.search(r'CLOACINA_CRATE_VERSION:\s*&str\s*=\s*"([^"]+)"', _read(_SCAFFOLD[1]))
    out.append((_SCAFFOLD[0], m.group(1) if m else "<missing>", _minor(source)))
    m = re.search(r'^version\s*=\s*"([^"]+)"', _read(_UI_CRATE[1]), re.MULTILINE)
    out.append((_UI_CRATE[0], m.group(1) if m else "<missing>", source))
    minor = _minor(source)
    for rel in _example_manifests():
        for mm in _EXAMPLE_PIN.finditer(_read(rel)):
            out.append((f"example pin · {rel}", mm.group(2), minor))
    for label, rel in _HELM_CHARTS:
        m = re.search(r'^appVersion:\s*"([^"]+)"', _read(rel), re.MULTILINE)
        out.append((label, m.group(1) if m else "<missing>", source))
    for rel in _COMPOSE_FILES:
        tags = _COMPOSE_IMAGE_TAG.findall(_read(rel))
        if not tags:
            out.append((f"compose image tag · {rel}", "<missing>", source))
        for _, tag in tags:
            out.append((f"compose image tag · {rel}", tag, source))
    for rel in _doc_files():
        text = _read(rel)
        for mm in _DOC_CRATE_PIN.finditer(text):
            out.append((f"docs pin · {rel}", mm.group(2), minor))
        for mm in _doc_image_tags(rel, text):
            out.append((f"docs image tag · {rel}", mm.group(2), source))
        for mm in _DOC_INSTALLER.finditer(text):
            out.append((f"docs installer · {rel}", mm.group(2), source))
    return out


def mismatches():
    source = source_version()
    return source, [(lbl, got, exp) for (lbl, got, exp) in found_versions(source) if got != exp]


def set_version(new: str) -> None:
    source_minor = _minor(new)
    cargo = _read("Cargo.toml")
    cargo = re.sub(
        r"(\[workspace\.package\][^\[]*?\bversion\s*=\s*\")[^\"]+(\")",
        lambda mm: mm.group(1) + new + mm.group(2),
        cargo,
        count=1,
        flags=re.DOTALL,
    )
    cargo = re.sub(
        r"^(cloacina[\w-]*\s*=\s*\{\s*version\s*=\s*\")[^\"]+(\"[^}]*path\s*=\s*\"crates/)",
        lambda mm: mm.group(1) + new + mm.group(2),
        cargo,
        flags=re.MULTILINE,
    )
    _write("Cargo.toml", cargo)
    for _, rel in _JSON_FILES:
        t = _read(rel)
        t = re.sub(r'("version"\s*:\s*")[^"]+(")', r"\g<1>" + new + r"\g<2>", t, count=1)
        _write(rel, t)
    t = _read(_PY_PYPROJECT[1])
    t = re.sub(r'^(version\s*=\s*")[^"]+(")', r"\g<1>" + new + r"\g<2>", t, count=1, flags=re.MULTILINE)
    _write(_PY_PYPROJECT[1], t)
    t = _read(_PY_INIT[1])
    t = re.sub(r'(__version__\s*=\s*")[^"]+(")', r"\g<1>" + new + r"\g<2>", t, count=1)
    _write(_PY_INIT[1], t)
    t = _read(_SCAFFOLD[1])
    t = re.sub(r'(CLOACINA_CRATE_VERSION:\s*&str\s*=\s*")[^"]+(")', r"\g<1>" + source_minor + r"\g<2>", t, count=1)
    _write(_SCAFFOLD[1], t)
    t = _read(_UI_CRATE[1])
    t = re.sub(r'^(version\s*=\s*")[^"]+(")', r"\g<1>" + new + r"\g<2>", t, count=1, flags=re.MULTILINE)
    _write(_UI_CRATE[1], t)
    for rel in _example_manifests():
        t = _read(rel)
        t2 = _EXAMPLE_PIN.sub(lambda mm: mm.group(1) + source_minor + mm.group(3), t)
        if t2 != t:
            _write(rel, t2)
    for _, rel in _HELM_CHARTS:
        t = _read(rel)
        t = re.sub(r'^(appVersion:\s*")[^"]+(")', r"\g<1>" + new + r"\g<2>", t, count=1, flags=re.MULTILINE)
        _write(rel, t)
    for rel in _COMPOSE_FILES:
        _write(rel, _COMPOSE_IMAGE_TAG.sub(lambda mm: mm.group(1) + new, _read(rel)))
    for rel in _doc_files():
        t = _read(rel)
        t2 = _DOC_CRATE_PIN.sub(lambda mm: mm.group(1) + source_minor + mm.group(3), t)
        for mm in reversed(_doc_image_tags(rel, t2)):
            t2 = t2[: mm.start(2)] + new + t2[mm.end(2):]
        t2 = _DOC_INSTALLER.sub(lambda mm: mm.group(1) + new, t2)
        if t2 != t:
            _write(rel, t2)


UNRELEASED_STUB = "## [Unreleased]\n\n### Changed (breaking)\n\n### Upgrade notes\n\n"


def _drop_empty_subsections(block: str) -> str:
    """Remove `### ...` headings that have nothing under them."""
    return re.sub(r"^###[^\n]*\n\s*(?=^###|\Z)", "", block, flags=re.MULTILINE)


def release_changelog(text: str, new: str, date: str, entries=()) -> str:
    """The changelog of a bump to `new` (CLOACINA-T-1089).

    `## [Unreleased]` becomes `## [new] - date`, with the entry files
    (`entries`: [(file name, text)], CLOACINA-T-1689) joined into its
    sections and its empty subsections dropped, and a new empty
    `## [Unreleased]` goes above it. With no Unreleased section, both go
    above the first version. A changelog that already has `## [new]` is
    returned as it is.
    """
    if re.search(rf"^##\s*\[{re.escape(new)}\]", text, re.MULTILINE):
        return text
    m = re.search(r"^##\s*\[Unreleased\][^\n]*\n", text, re.MULTILINE | re.IGNORECASE)
    if m:
        nxt = re.search(r"^##\s*\[", text[m.end():], re.MULTILINE)
        start, end = m.start(), (m.end() + nxt.start() if nxt else len(text))
        body = text[m.end():end].lstrip("\n")
    else:
        m = re.search(r"^##\s*\[", text, re.MULTILINE)
        if not m:
            text = text.rstrip() + "\n\n"
        start = end = m.start() if m else len(text)
        body = ""
    body = _drop_empty_subsections(changelog_entries.join(body, entries))
    released = f"## [{new}] - {date}\n\n" + (body.rstrip() + "\n\n" if body.strip() else "")
    return text[:start] + UNRELEASED_STUB + released + text[end:]


def changelog_stub(new: str) -> None:
    import datetime

    cl = PROJECT_ROOT / "CHANGELOG.md"
    if not cl.exists():
        return
    text = cl.read_text()
    folder = PROJECT_ROOT / changelog_entries.FOLDER
    names = changelog_entries.entry_names(p.name for p in folder.glob("*.md"))
    entries = [(name, (folder / name).read_text()) for name in names]
    bad = [f"{changelog_entries.FOLDER}/{name}: {problem}"
           for name, entry in entries for problem in changelog_entries.problems(entry)]
    if bad:
        raise SystemExit("release bump: fix the changelog entry files first:\n  " + "\n  ".join(bad))
    released = release_changelog(text, new, datetime.date.today().isoformat(), entries)
    if released == text:
        return
    cl.write_text(released)
    for name in names:
        (folder / name).unlink()


def run_check() -> int:
    source, bad = mismatches()
    if not bad:
        print(f"version-lockstep OK — {len(found_versions(source))} touchpoints all at {source}")
        return 0
    print(f"version DRIFT — canonical [workspace.package] version is {source}:", file=sys.stderr)
    for lbl, got, exp in bad:
        print(f"  ✗ {lbl}: found {got!r}, expected {exp!r}", file=sys.stderr)
    print("\nRun `angreal release bump <version>` to set every touchpoint from one input.", file=sys.stderr)
    return 1


def run_bump(new: str) -> int:
    if not _SEMVER.match(new):
        print(f"release bump: {new!r} is not MAJOR.MINOR.PATCH semver", file=sys.stderr)
        return 1
    old = source_version()
    changelog_stub(new)
    set_version(new)
    _, bad = mismatches()
    if bad:
        print("WARNING: touchpoints still drifted after bump:", file=sys.stderr)
        for lbl, got, exp in bad:
            print(f"  ✗ {lbl}: {got!r} != {exp!r}", file=sys.stderr)
        return 1
    print(f"bumped {old} -> {new} across all core touchpoints; CHANGELOG [Unreleased] and the "
          f"entry files of {changelog_entries.FOLDER}/ are now [{new}] under a new empty "
          "[Unreleased]; version-lockstep verified.")
    print(f"Next: review, commit, then `git tag v{new}` when ready.")
    return 0


def main(argv) -> int:
    if not argv or argv[0] == "check":
        return run_check()
    if argv[0] == "bump":
        if len(argv) < 2:
            print("usage: version_lockstep.py bump <version>", file=sys.stderr)
            return 2
        return run_bump(argv[1])
    print(f"unknown command {argv[0]!r} (expected: check | bump <version>)", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
