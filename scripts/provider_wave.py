#!/usr/bin/env python3
"""
CLOACINA-T-0872 — provider release WAVE orchestration.

Providers version independently of core (ADR CLOACINA-A-0010) and release in WAVES:
one batched ceremony covers every provider in providers/. Each wave
CLASSIFIES (bumped vs unchanged against crates.io), GUARDS candidates
(changelog entry, no path deps, publish allowed), CERTIFIES everyone
identically (the certify/ harness resolves core from crates.io and runs the
provider E2E — the compat claim is EARNED, re-earned even for unchanged
providers), PUBLISHES only the candidates, and RECORDS the tested set in
providers/COMPAT.toml.

Standalone (no angreal import) so CI workflows and the pre-commit style
guards can run it directly:

    python scripts/provider_wave.py classify [--json]
    python scripts/provider_wave.py guard <provider-dir-name>
    python scripts/provider_wave.py compat --wave <wave-id> [--certified <name>...] [--verdicts <dir>]
    python scripts/provider_wave.py pr-check --base <git-ref>
    python scripts/provider_wave.py matrix [--json]
    python scripts/provider_wave.py boundary <provider-dir-name>
    python scripts/provider_wave.py dev-patch on|off|status
    python scripts/provider_wave.py notes --wave <wave-id> --verdicts <dir> --matrix <json> [--dry-run]
    python scripts/provider_wave.py pin-core <provider-dir-name> <core-minor>
    python scripts/provider_wave.py gate --verdicts <dir> --matrix <json>
    python scripts/provider_wave.py support [--json] [--candidates]
    python scripts/provider_wave.py support-patch <provider-dir-name> --cargo-config <path>
    python scripts/provider_wave.py support-check <provider-dir-name>
    python scripts/provider_wave.py support-wait <crate> <version> [--timeout <seconds>]

COLLIERY-I-0699 (CLOACINA-T-1345): the wave workflow runs one matrix leg per
provider. `matrix` gives the legs: each `providers/cloacina-provider-*` folder
with a Cargo.toml, with the runtime, WASM target and certify services that its
`[package.metadata.cloacina]` names. `notes` writes the wave notes from the
verdict files of the legs.

The build boundary (Dylan, note n-6 on COLLIERY-I-0699): a provider's
committed manifest names the published core range it supports
(`cloacina-constructor-contract = "0.13"`), and a release builds the tagged
commit as committed. `dev-patch on` writes the git-ignored
`providers/.cargo/config.toml`, a `[patch.crates-io]` to the core crates in
`crates/`, for development and CI against unreleased core; cargo reads it
when it runs in a folder under providers/. The release never turns it on, and
`boundary` fails when it is on or a manifest has a path dep on `crates/`. It
also fails when a committed lock file takes a support crate from its folder
(CLOACINA-T-1595).

The release gate (CLOACINA-T-1365, decision 3 of COLLIERY-I-0699): a provider
certifies against each core minor of its window, the floor of its committed
core range and the next published minors, at most three. `matrix` gives one
leg per provider and core; `pin-core` resolves the leg's Cargo.lock files to
the published release of that core, with no change to the manifests. One
failed leg refuses the provider's publish (`gate`), and COMPAT.toml gets one
row per provider and core.

Support crates (`[package.metadata.cloacina] provider = false`, CLOACINA-T-1593):
a support crate is a candidate when its local version is not on crates.io
(`support`). A tag run publishes each candidate before the certify legs
start, and `support-wait` holds until the crates.io index serves it. In a
tag run, `support-check` fails a leg whose provider needs a support crate
version that crates.io does not have. In a dry run, nothing is published:
`support-patch` writes a `[patch.crates-io]` for the unpublished support
crates of one provider, and nothing else, to the cargo config of the runner
(not a file of the checkout), so the leg certifies against the local support
crate. Its verdict says so.

`pr-check` is the PR guard: any provider whose src/ changed relative to
--base must carry a version bump (vs crates.io) and a matching CHANGELOG
entry — main stays self-describing so wave-day needs no archaeology.
"""

import argparse
import json
import re
import subprocess
import sys
import urllib.error
from pathlib import Path

import fetch_retry

REPO = Path(__file__).resolve().parent.parent
PROVIDERS_DIR = REPO / "providers"
COMPAT = PROVIDERS_DIR / "COMPAT.toml"
UA = "cloacina-provider-wave (https://github.com/colliery-io/cloacina)"


# The services a certify harness can ask for in
# `[package.metadata.cloacina] certify-services`. The wave workflow starts each.
KNOWN_SERVICES = ("postgres", "mysql", "kafka", "aws-emulator")
DEFAULT_WASM_TARGET = "wasm32-wasip2"
WASM_TARGETS = ("wasm32-wasip2", "wasm32-wasip3")
PROVIDER_PREFIX = "cloacina-provider-"


def providers():
    """Provider crate dirs: `providers/cloacina-provider-*` with a Cargo.toml.
    Other folders under providers/ (for example a test emulator) are not
    providers. A support crate that the providers use (`[package.metadata.cloacina]
    provider = false`, CLOACINA-T-1452) is not a provider: it has no members
    and no certify harness, and a wave does not release it."""
    out = []
    for d in sorted(PROVIDERS_DIR.iterdir()):
        cargo = d / "Cargo.toml"
        if d.is_dir() and d.name.startswith(PROVIDER_PREFIX) and cargo.exists() \
                and not is_support_crate(cargo):
            out.append(d)
    return out


def support_crates():
    """Support crate dirs: `providers/cloacina-provider-*` with a Cargo.toml
    that says `provider = false`."""
    return [d for d in sorted(PROVIDERS_DIR.iterdir())
            if d.is_dir() and d.name.startswith(PROVIDER_PREFIX)
            and (d / "Cargo.toml").exists() and is_support_crate(d / "Cargo.toml")]


def is_support_crate(cargo_toml: Path) -> bool:
    """True when the manifest says `provider = false` in `[package.metadata.cloacina]`."""
    return bool(re.search(r"^\s*provider\s*=\s*false\b", cloacina_metadata(cargo_toml), re.MULTILINE))


def manifest_field(cargo_toml: Path, field: str):
    m = re.search(rf'^{field}\s*=\s*"([^"]+)"', cargo_toml.read_text(), re.MULTILINE)
    return m.group(1) if m else None


def crates_io_version(name: str):
    """Newest published version on crates.io, or None if never published."""
    url = f"https://crates.io/api/v1/crates/{name}"
    try:
        data = json.loads(fetch_retry.fetch(url, headers={"User-Agent": UA}).body)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise
    return data["crate"]["newest_version"]


CORE_CONTRACT = "cloacina-constructor-contract"
# The core minors a provider release certifies against (CLOACINA-T-1365).
CORE_WINDOW = 3


def parse_version(text: str):
    """(major, minor, patch) of a release version, or None (a pre-release)."""
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", text.strip())
    return tuple(int(x) for x in m.groups()) if m else None


def minor_key(minor: str) -> tuple:
    """`"0.13"` -> (0, 13)."""
    major, _, rest = minor.partition(".")
    return int(major), int(rest)


def core_range(cargo_toml: Path):
    """The committed range of `cloacina-constructor-contract`: the string form
    (`= "0.13"`) or the `version` of the table form
    (`= { version = ">=0.13, <0.16", features = [..] }`). A path dep has none."""
    text = cargo_toml.read_text()
    m = re.search(rf'^{CORE_CONTRACT}\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if m:
        return m.group(1).strip()
    m = re.search(rf"^{CORE_CONTRACT}\s*=\s*\{{([^}}]*)\}}", text, re.MULTILINE)
    if m and not re.search(r"\bpath\s*=", m.group(1)):
        v = re.search(r'\bversion\s*=\s*"([^"]+)"', m.group(1))
        if v:
            return v.group(1).strip()
    return None


def floor_of(requirement: str):
    """The lowest core minor a Cargo version requirement admits, as `"0.13"`:
    from its first comparator (`0.13`, `^0.13`, `~0.13.1`, `=0.13.0`,
    `>=0.13, <0.16`). None when the requirement has no lower bound."""
    first = requirement.split(",")[0].strip()
    m = re.fullmatch(r"(\^|~|=|>=)?\s*(\d+)(?:\.(\d+))?(?:\.\d+)?", first)
    if not m:
        return None
    return f"{m.group(2)}.{m.group(3) or 0}"


def core_floor(cargo_toml: Path):
    """The provider's core floor: the lowest minor of its committed core range
    (decision 2 of COLLIERY-I-0699), or None (a path dep, or no lower bound)."""
    req = core_range(cargo_toml)
    return floor_of(req) if req else None


def core_window(floor: str, published: list, size: int = CORE_WINDOW) -> list:
    """The core minors a release certifies against (CLOACINA-T-1365): the
    floor, then the next published minors, at most `size`. Only minors with a
    published release count; a pre-release does not."""
    minors = {v[:2] for v in (parse_version(x) for x in published) if v}
    above = sorted(m for m in minors if m >= minor_key(floor))
    return [f"{a}.{b}" for a, b in above[:size]]


def newest_patch(versions: list, minor: str):
    """The newest release of `minor` in `versions`, or None."""
    want = minor_key(minor)
    hits = sorted(v for v in (parse_version(x) for x in versions) if v and v[:2] == want)
    return ".".join(map(str, hits[-1])) if hits else None


def crate_versions(name: str) -> list:
    """The versions of `name` on crates.io that are not yanked ([] if none)."""
    url = f"https://crates.io/api/v1/crates/{name}/versions"
    try:
        data = json.loads(fetch_retry.fetch(url, headers={"User-Agent": UA}).body)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return []
        raise
    return [v["num"] for v in data["versions"] if not v.get("yanked")]


def cloacina_metadata(cargo_toml: Path) -> str:
    """The text of the `[package.metadata.cloacina]` table, or ""."""
    m = re.search(
        r"^\[package\.metadata\.cloacina\](.*?)(?=^\[|\Z)",
        cargo_toml.read_text(),
        re.MULTILINE | re.DOTALL,
    )
    return m.group(1) if m else ""


def wasm_target(cargo_toml: Path):
    """The WASM target of a WASM provider (`wasm-target`, default
    wasm32-wasip2), or None for a native provider."""
    if provider_runtime(cargo_toml) == "native":
        return None
    m = re.search(r'^\s*wasm-target\s*=\s*"([^"]+)"', cloacina_metadata(cargo_toml), re.MULTILINE)
    target = m.group(1) if m else DEFAULT_WASM_TARGET
    if target not in WASM_TARGETS:
        raise ValueError(f"{cargo_toml}: wasm-target {target!r} is not one of {WASM_TARGETS}")
    return target


def certify_services(cargo_toml: Path) -> list:
    """The services the certify harness needs (`certify-services`, default none)."""
    m = re.search(
        r"^\s*certify-services\s*=\s*\[([^\]]*)\]", cloacina_metadata(cargo_toml), re.MULTILINE
    )
    if not m:
        return []
    services = re.findall(r'"([^"]+)"', m.group(1))
    unknown = [x for x in services if x not in KNOWN_SERVICES]
    if unknown:
        raise ValueError(
            f"{cargo_toml}: unknown certify-services {unknown}; known: {list(KNOWN_SERVICES)}"
        )
    return services


def provider_runtime(cargo_toml: Path):
    """The provider's EMISSION RUNTIME — "native" when the crate declares
    `[package.metadata.cloacina] runtime = "native"` (what the bundler reads to
    build a host cdylib instead of a wasm32-wasip2 component), else "wasm".

    CLOACINA-T-0920: this is a load-bearing part of a provider's contract, not just
    a build detail. Capability `grants` are ENFORCED on wasm and merely ADVISORY on
    native, so a wasm→native flip silently downgrades every consumer's trust
    posture. Recorded in COMPAT.toml and diffed by `pr-check`.
    """
    text = cargo_toml.read_text()
    m = re.search(
        r"^\[package\.metadata\.cloacina\](.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL
    )
    if m and re.search(r'^\s*runtime\s*=\s*"native"', m.group(1), re.MULTILINE):
        return "native"
    return "wasm"


def compat_rows() -> list:
    """Parse providers/COMPAT.toml into a list of rows ({key: value}), one per
    provider and core version (CLOACINA-T-1365). Tolerant of rows written
    before a key existed (e.g. pre-T-0920 rows have no `runtime`)."""
    rows = []
    if not COMPAT.exists():
        return rows
    for block in COMPAT.read_text().split("[[provider]]")[1:]:
        kv = dict(re.findall(r'^(\w+)\s*=\s*"([^"]*)"', block, re.MULTILINE))
        if "name" in kv:
            rows.append(kv)
    return rows


def compat_latest() -> dict:
    """{name: the row of its newest certified core} from COMPAT.toml."""
    out = {}
    for row in compat_rows():
        prev = out.get(row["name"])
        if prev is None or core_sort(row.get("certified_core")) >= core_sort(prev.get("certified_core")):
            out[row["name"]] = row
    return out


def core_sort(core) -> tuple:
    """A sort key for a core minor; `unknown` or none sorts first."""
    try:
        return minor_key(core)
    except (AttributeError, TypeError, ValueError):
        return (-1, -1)


def classify():
    """[(dir, name, local_version, published_version, is_candidate)]"""
    rows = []
    for d in providers():
        name = manifest_field(d / "Cargo.toml", "name")
        local = manifest_field(d / "Cargo.toml", "version")
        published = crates_io_version(name)
        rows.append((d, name, local, published, local != published))
    return rows


def guard(provider_dir: Path) -> list:
    """Candidate guards. Returns a list of failures (empty == pass)."""
    fails = []
    cargo = provider_dir / "Cargo.toml"
    text = cargo.read_text()
    version = manifest_field(cargo, "version")

    changelog = provider_dir / "CHANGELOG.md"
    if not changelog.exists():
        fails.append("no CHANGELOG.md")
    elif not re.search(rf"^##\s*\[{re.escape(version)}\]", changelog.read_text(), re.MULTILINE):
        fails.append(f"CHANGELOG.md has no entry for [{version}]")

    # Ship form: no path deps anywhere in the provider manifest.
    for m in re.finditer(r"^\s*[\w-]+\s*=\s*\{[^}]*path\s*=", text, re.MULTILINE):
        fails.append(f"path dep in Cargo.toml: {m.group(0).strip()[:60]}")
    # The build boundary: the certify harness resolves core from crates.io and
    # the dev patch is off. (Path deps of the provider manifest: just above.)
    own = f"{cargo.relative_to(REPO)}: path dep"
    fails += [f for f in boundary(provider_dir) if not f.startswith(own)]

    if re.search(r"^publish\s*=\s*false", text, re.MULTILINE):
        fails.append("publish = false still set (wave prep must flip it)")

    if core_floor(cargo) is None:
        fails.append("no cloacina-constructor-contract version range with a floor found")

    return fails


def write_compat(wave_id: str, certified: dict):
    """Regenerate providers/COMPAT.toml: one row per provider and core version.
    `certified` = {provider name: [core minors]} of the legs that passed their
    certify harness in THIS wave, even when another leg of the provider failed;
    its rows are these. A provider with no passing leg keeps the rows it last
    earned, with the old wave id."""
    old = {}
    for row in compat_rows():
        old.setdefault(row["name"], []).append(row)

    lines = [
        "# GENERATED by scripts/provider_wave.py (CLOACINA-T-0872) — the tested set.",
        "# A row is a MACHINE-EARNED claim: this provider version passed its",
        "# certify/ harness (core resolved from crates.io) in the named wave.",
        "# One row per provider and core minor certified (CLOACINA-T-1365).",
        "# Do not hand-edit rows; hand-edits are lies about test evidence.",
        "#",
        "# `runtime` is part of the claim (CLOACINA-T-0920): grants are ENFORCED on",
        "# wasm and ADVISORY on native, so changing it is a MAJOR/breaking change.",
        "# `pr-check` diffs this field against the crate and fails an unbumped flip.",
        "",
    ]
    for d in providers():
        name = manifest_field(d / "Cargo.toml", "name")
        version = manifest_field(d / "Cargo.toml", "version")
        floor = core_floor(d / "Cargo.toml") or "unknown"
        runtime = provider_runtime(d / "Cargo.toml")
        if certified.get(name):
            rows = [(version, core, wave_id, runtime)
                    for core in sorted(set(certified[name]), key=core_sort)]
        elif name in old:
            # Preserve the previously EARNED claims verbatim, including the
            # runtime they were certified at (an uncertified flip must not
            # launder itself into the record by regenerating the file).
            rows = [(
                prev.get("version", version),
                prev.get("certified_core", floor),
                prev.get("wave", "never-certified"),
                prev.get("runtime", runtime),
            ) for prev in old[name]]
        else:
            rows = [(version, floor, "never-certified", runtime)]
        for row in rows:
            lines += [
                "[[provider]]",
                f'name = "{name}"',
                f'version = "{row[0]}"',
                f'certified_core = "{row[1]}"',
                f'wave = "{row[2]}"',
                f'runtime = "{row[3]}"',
                "",
            ]
    COMPAT.write_text("\n".join(lines))
    done = ", ".join(f"{n} ({', '.join(sorted(c, key=core_sort))})"
                     for n, c in sorted(certified.items()) if c)
    print(f"wrote {COMPAT.relative_to(REPO)} (wave {wave_id}, certified: {done or '—'})")


def changed_providers(base: str):
    """Provider dirs whose src/ or Cargo.toml changed relative to `base`."""
    diff = subprocess.run(
        ["git", "diff", "--name-only", f"{base}...HEAD"],
        cwd=REPO, capture_output=True, text=True, check=False,
    )
    if diff.returncode != 0:
        sys.exit(f"pr-check: cannot compare HEAD with {base}: git finds no merge base. "
                 f"The checkout needs the history of both.\n{diff.stderr.strip()}")
    hit = set()
    for f in diff.stdout.splitlines():
        m = re.match(r"providers/([^/]+)/(src/|Cargo\.toml)", f)
        if m and not f.startswith(f"providers/{m.group(1)}/certify/"):
            hit.add(m.group(1))
    return [PROVIDERS_DIR / h for h in sorted(hit) if (PROVIDERS_DIR / h / "Cargo.toml").exists()]


# A dep whose inline table has `path = "../crates/<name>"` (any depth).
CORE_PATH_DEP = re.compile(
    r'^[ \t]*(?P<dep>[\w-]+)\s*=\s*\{[^}\n]*\bpath\s*=\s*"(?:\.\./)+crates/[\w-]+/?"',
    re.MULTILINE,
)
DEV_PATCH = PROVIDERS_DIR / ".cargo" / "config.toml"


def boundary(provider_dir: Path) -> list:
    """The build boundary of a release: the provider and its certify harness
    resolve core and the support crates from crates.io, as committed. Returns
    the failures."""
    fails = []
    if DEV_PATCH.exists():
        fails.append(f"{DEV_PATCH.relative_to(REPO)} exists: the dev patch is on "
                     "(`provider_wave.py dev-patch off`)")
    for cargo in (provider_dir / "Cargo.toml", provider_dir / "certify" / "Cargo.toml"):
        if not cargo.exists():
            continue
        text = cargo.read_text()
        rel = cargo.relative_to(REPO)
        for m in CORE_PATH_DEP.finditer(text):
            fails.append(f"{rel}: path dep on core: {m.group('dep')}")
        if re.search(r"^\[patch[.\]]", text, re.MULTILINE):
            fails.append(f"{rel}: has a [patch] table")
    return fails + lock_support_paths(provider_dir)


def lock_support_paths(provider_dir: Path) -> list:
    """CLOACINA-T-1595: the committed lock files of the provider and its
    certify harness take each support crate from crates.io. A lock file
    written with the support patch has the crate with no `source`. `cargo
    publish` resolves such an entry again and then refuses the changed tree.
    Returns the failures, each with the way out."""
    support = {manifest_field(d / "Cargo.toml", "name") for d in support_crates()}
    fails = []
    for lock in (provider_dir / "Cargo.lock", provider_dir / "certify" / "Cargo.lock"):
        if not lock.exists():
            continue
        for name, version, source in lock_packages(lock.read_text()):
            if name in support and source is None:
                fails.append(
                    f"{lock.relative_to(REPO)}: takes the support crate {name} {version} from "
                    "its folder, not from crates.io. When crates.io has that version, run "
                    "`cargo update --workspace` in the folder of the lock file and commit it")
    return fails


def lock_packages(lock_text: str) -> list:
    """[(name, version, source)] of a Cargo.lock. `source` is None for a crate
    from a folder."""
    out = []
    for block in lock_text.split("[[package]]")[1:]:
        name, version, source = (
            re.search(rf'^{field} = "([^"]+)"', block, re.MULTILINE)
            for field in ("name", "version", "source"))
        if name and version:
            out.append((name.group(1), version.group(1), source.group(1) if source else None))
    return out


def core_crates() -> list:
    """(name, dir) of each publishable crate in crates/."""
    out = []
    for cargo in sorted((REPO / "crates").glob("*/Cargo.toml")):
        text = cargo.read_text()
        name = manifest_field(cargo, "name")
        if name and not re.search(r"^publish\s*=\s*false", text, re.MULTILINE):
            out.append((name, cargo.parent))
    return out


def dev_patch_text() -> str:
    lines = [
        "# GENERATED by `scripts/provider_wave.py dev-patch on` (COLLIERY-I-0699).",
        "# Development and CI only: providers build against the core crates in",
        "# crates/. A release never turns this on. Remove: `dev-patch off`.",
        "# The patch applies only when the crate version in crates/ is in the",
        "# provider's range; cargo warns about each patch that a provider does not use.",
        "",
        "[patch.crates-io]",
    ]
    lines += [f'{name} = {{ path = "{d.resolve()}" }}' for name, d in core_crates()]
    return "\n".join(lines) + "\n"


def dev_patch(action: str) -> str:
    if action == "on":
        DEV_PATCH.parent.mkdir(exist_ok=True)
        DEV_PATCH.write_text(dev_patch_text())
        return f"dev patch on: {DEV_PATCH.relative_to(REPO)} ({len(core_crates())} core crates)"
    if action == "off":
        if DEV_PATCH.exists():
            DEV_PATCH.unlink()
        if DEV_PATCH.parent.exists() and not any(DEV_PATCH.parent.iterdir()):
            DEV_PATCH.parent.rmdir()
        return "dev patch off"
    return "dev patch " + ("on" if DEV_PATCH.exists() else "off")


def support_rows(versions_of=crate_versions) -> list:
    """One row per support crate: a candidate when its local version is not
    on crates.io (CLOACINA-T-1593)."""
    rows = []
    for d in support_crates():
        cargo = d / "Cargo.toml"
        name, local = manifest_field(cargo, "name"), manifest_field(cargo, "version")
        rows.append({"dir": d.name, "name": name, "version": local,
                     "candidate": local not in versions_of(name)})
    return rows


def support_deps(provider_dir: Path) -> list:
    """The support crates that a provider or its certify harness names as a
    dependency: [(dir, name, local version)]."""
    texts = [c.read_text() for c in (provider_dir / "Cargo.toml", provider_dir / "certify" / "Cargo.toml")
             if c.exists()]
    out = []
    for d in support_crates():
        name = manifest_field(d / "Cargo.toml", "name")
        if any(re.search(rf"^\s*{re.escape(name)}\s*=", t, re.MULTILINE) for t in texts):
            out.append((d, name, manifest_field(d / "Cargo.toml", "version")))
    return out


def support_patch(provider_dir: Path, cargo_config: Path, versions_of=crate_versions) -> list:
    """Dry run only. Write a `[patch.crates-io]` to `cargo_config` for each
    support crate of the provider whose local version is not on crates.io,
    and for nothing else (never core). Returns [(name, version)] patched.
    `cargo_config` is the cargo config of the runner, not a file of the
    checkout: `boundary` still refuses a committed `[patch]`. Refuses to
    write over a cargo config that exists."""
    local = [(d, n, v) for d, n, v in support_deps(provider_dir) if v not in versions_of(n)]
    if not local:
        return []
    if cargo_config.exists():
        raise ValueError(f"{cargo_config} exists: the support patch does not write over it")
    lines = [
        "# GENERATED by `scripts/provider_wave.py support-patch` (CLOACINA-T-1593).",
        "# A dry run of the provider wave only: the support crates that are not",
        "# on crates.io, from their folders. Never core, never a tag run.",
        "",
        "[patch.crates-io]",
    ]
    lines += [f'{n} = {{ path = "{d.resolve()}" }}' for d, n, _ in local]
    cargo_config.parent.mkdir(parents=True, exist_ok=True)
    cargo_config.write_text("\n".join(lines) + "\n")
    return [(n, v) for _, n, v in local]


INDEX = "https://index.crates.io"


def index_path(name: str) -> str:
    """The path of a crate in the crates.io sparse index."""
    n = name.lower()
    if len(n) <= 2:
        return f"{len(n)}/{n}"
    if len(n) == 3:
        return f"3/{n[0]}/{n}"
    return f"{n[:2]}/{n[2:4]}/{n}"


def index_has(name: str, version: str) -> bool:
    """True when the crates.io sparse index, which cargo reads, has `version`
    of `name` (not yanked). The API can show a version before the index does."""
    try:
        body = fetch_retry.fetch(
            f"{INDEX}/{index_path(name)}",
            headers={"User-Agent": UA, "Cache-Control": "no-cache"}).body.decode()
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return False
        raise
    for line in body.splitlines():
        if line.strip():
            entry = json.loads(line)
            if entry.get("vers") == version and not entry.get("yanked"):
                return True
    return False


def support_check(provider_dir: Path, has=index_has) -> list:
    """A tag run: each support crate of the provider is on crates.io at its
    local version. Returns the failures."""
    return [f"{n} {v} is not on crates.io (the support crate job publishes it first)"
            for _, n, v in support_deps(provider_dir) if not has(n, v)]


def support_wait(name: str, version: str, timeout: float = 900, every: float = 15,
                 has=index_has, sleep=None) -> bool:
    """Wait until the crates.io index serves `version` of `name`."""
    import time
    sleep = sleep or time.sleep
    waited = 0.0
    while True:
        if has(name, version):
            return True
        if waited >= timeout:
            return False
        sleep(every)
        waited += every


def matrix_rows(published_lookup=crates_io_version, core_lookup=None) -> list:
    """One row per provider and core minor of its window (CLOACINA-T-1365):
    what each wave leg needs. The window is the floor of the provider's
    committed core range, then the next published minors, at most
    CORE_WINDOW. A provider with no floor, or no published minor in its
    window, gets one row with `core` empty and `core_error` set: its leg fails
    and the provider is left out."""
    if core_lookup is None:
        core_lookup = crate_versions
    core_published = None
    rows = []
    for d in providers():
        cargo = d / "Cargo.toml"
        name = manifest_field(cargo, "name")
        local = manifest_field(cargo, "version")
        published = published_lookup(name)
        base = {
            "dir": d.name,
            "name": name,
            "version": local,
            "published": published or "",
            "candidate": local != published,
            "runtime": provider_runtime(cargo),
            "wasm_target": wasm_target(cargo) or "",
            "services": certify_services(cargo),
        }
        floor = core_floor(cargo)
        window, error = [], ""
        if floor is None:
            error = (f"no core floor: {CORE_CONTRACT} has no committed version range "
                     f"with a lower bound ({core_range(cargo) or 'a path dep'})")
        else:
            if core_published is None:
                core_published = core_lookup(CORE_CONTRACT)
            window = core_window(floor, core_published)
            if not window:
                error = f"no published core at or above the floor {floor}"
        base.update({"floor": floor or "", "window": window})
        for core in window or [""]:
            rows.append(dict(base, core=core, core_error=error,
                             first=core == (window[0] if window else "")))
    return rows


def lock_core_packages(lock_text: str) -> list:
    """[(name, version)] of the core crates (`cloacina*`, not a provider) that a
    Cargo.lock takes from crates.io."""
    return [(n, version) for n, version, source in lock_packages(lock_text)
            if (n == "cloacina" or n.startswith("cloacina-")) and not n.startswith(PROVIDER_PREFIX)
            and (source or "").startswith("registry+")]


def pin_core(folder: Path, core: str, versions_of=crate_versions, run=subprocess.run) -> list:
    """Resolve the core crates of `folder` (a provider or its certify harness)
    to the newest published release of `core`, in its Cargo.lock, with
    `cargo update --precise`. The manifests are not changed: the committed
    range must admit `core`. Returns the failures (empty == pinned)."""
    lock = folder / "Cargo.lock"
    if not lock.exists():
        r = run(["cargo", "generate-lockfile"], cwd=folder)
        if r.returncode != 0:
            return [f"{folder.name}: cargo generate-lockfile failed"]
    cache = {}
    for _ in range(50):
        off = [(n, v) for n, v in lock_core_packages(lock.read_text())
               if (parse_version(v) or (0, 0, 0))[:2] != minor_key(core)]
        if not off:
            return []
        # A crate that another crate of the old core still holds back fails
        # alone; try the next one. Fail when none of them moves.
        refused = []
        for name, version in off:
            if name not in cache:
                cache[name] = newest_patch(versions_of(name), core)
            target = cache[name]
            if target is None:
                return [f"{folder.name}: {name} has no published release of core {core}"]
            r = run(["cargo", "update", "-p", f"{name}@{version}", "--precise", target], cwd=folder)
            if r.returncode == 0:
                break
            refused.append(f"{name} {target}")
        else:
            return [f"{folder.name}: cannot resolve {', '.join(refused)} (core {core}); "
                    "does the committed range admit it?"]
    return [f"{folder.name}: the core crates did not settle on core {core}"]


# The state of a provider in a wave, from its verdicts.
def provider_state(v) -> str:
    if v is None:
        return "left out: the wave leg wrote no verdict"
    if not v.get("certified"):
        return f"left out: {v.get('failed_step') or 'certify'} failed"
    state = _certified_state(v)
    if v.get("local_support"):
        state += f" (certified against the local {v['local_support']}, not on crates.io)"
    return state


def _certified_state(v) -> str:
    published = v.get("published", "no")
    if published == "yes":
        return f"published {v.get('version')}"
    if published == "dry-run":
        return f"certified; `cargo publish --dry-run` of {v.get('version')} passed"
    if published == "failed":
        return f"certified; publish of {v.get('version')} failed"
    if published == "pending":
        return f"certified; {v.get('version')} not published (the publish job did not run)"
    return "certified (no new version)"


def read_verdicts(verdict_dir: Path, matrix=()) -> dict:
    """{provider name: verdict} from the `*.json` verdict files of the legs.

    A provider has one certify verdict per core of its window (`core`). It is
    certified only when every leg certified (CLOACINA-T-1365); `cores` maps each
    core to its outcome, and `failed_step` is the step of the first failed leg,
    which names its core. A publish verdict (`"stage": "publish"`) then sets
    `published`.

    `matrix` has the rows of the legs of the wave (`matrix --json`). A leg of
    it with no verdict file is a failed leg (CLOACINA-T-1751): a leg that gets
    no runner writes none."""
    files = [v for v in all_verdict_files(verdict_dir) if v.get("stage") != "support"]
    out = {}
    legs = [v for v in files if v.get("stage") != "publish"]
    seen = {(v["name"], v.get("core") or "") for v in legs}
    legs += [{"name": r["name"], "dir": r["dir"], "version": r["version"],
              "candidate": r["candidate"], "core": r["core"], "certified": False,
              "failed_step": f"certify against core {r['core'] or 'none'} (no verdict)"}
             for r in matrix if (r["name"], r["core"]) not in seen]
    legs.sort(key=lambda v: core_sort(v.get("core")))
    for v in legs:
        p = out.setdefault(v["name"], {"name": v["name"], "cores": {}, "certified": True,
                                       "published": "no", "failed_step": ""})
        for key in ("version", "candidate", "dir", "local_support"):
            if key in v:
                p[key] = v[key]
        p["cores"][v.get("core") or ""] = bool(v.get("certified"))
        if not v.get("certified"):
            p["certified"] = False
            if not p["failed_step"]:
                p["failed_step"] = v.get("failed_step") or "certify"
        if v.get("published", "no") != "no":
            p["published"] = v["published"]
    for v in files:
        if v.get("stage") == "publish":
            out.setdefault(v["name"], {"name": v["name"], "cores": {}}).update(v)
    return out


def all_verdict_files(verdict_dir: Path) -> list:
    return [json.loads(f.read_text()) for f in sorted(Path(verdict_dir).rglob("*.json"))]


def read_support_verdicts(verdict_dir: Path) -> list:
    """The verdicts of the support crate jobs (`"stage": "support"`)."""
    return sorted((v for v in all_verdict_files(verdict_dir) if v.get("stage") == "support"),
                  key=lambda v: v["name"])


def support_state(v) -> str:
    return {"yes": f"published {v.get('version')}",
            "dry-run": f"`cargo publish --dry-run` of {v.get('version')} passed",
            "failed": f"publish of {v.get('version')} failed",
            "dry-run-failed": f"`cargo publish --dry-run` of {v.get('version')} failed"}.get(
                v.get("published"), "not published")


def certified_cores(verdicts: dict) -> dict:
    """{name: [core minors]} of the legs that passed, for COMPAT.toml. A
    provider with a failed leg still records its passing legs (Dylan,
    COLLIERY-I-0699); the failed leg refuses its publish (`gate_rows`)."""
    out = {}
    for n, v in verdicts.items():
        cores = sorted((c for c, ok in v.get("cores", {}).items() if c and ok), key=core_sort)
        if cores:
            out[n] = cores
    return out


def gate_rows(verdicts: dict) -> list:
    """The publish matrix: the candidates certified against each core of their
    window."""
    return [{"dir": v["dir"], "name": n, "version": v["version"]}
            for n, v in sorted(verdicts.items())
            if v.get("certified") and v.get("candidate") and v.get("dir")]


def wave_notes(wave_id: str, verdicts: dict, dry_run: bool, support=()) -> str:
    lines = [
        f"## Provider wave {wave_id}" + (" (dry run: nothing published)" if dry_run else ""),
        "",
        "| Provider | Version | Runtime | Core | State |",
        "|---|---|---|---|---|",
    ]
    for d in providers():
        cargo = d / "Cargo.toml"
        name = manifest_field(cargo, "name")
        v = verdicts.get(name)
        version = (v or {}).get("version") or manifest_field(cargo, "version")
        cores = (v or {}).get("cores", {})
        core = ", ".join(f"{c} {'pass' if ok else 'fail'}"
                         for c, ok in sorted(cores.items(), key=lambda x: core_sort(x[0])) if c) or "—"
        lines.append(f"| `{name}` | {version} | {provider_runtime(cargo)} | {core} | {provider_state(v)} |")
    if support:
        lines += ["", "Support crates:", "", "| Crate | Version | State |", "|---|---|---|"]
        lines += [f"| `{v['name']}` | {v.get('version')} | {support_state(v)} |" for v in support]
    lines += ["", "Tested set: `providers/COMPAT.toml`."]
    return "\n".join(lines) + "\n"


def cmd_classify(args) -> int:
    rows = classify()
    if args.json:
        print(json.dumps([
            {"dir": d.name, "name": name, "local": local, "published": pub, "candidate": cand}
            for d, name, local, pub, cand in rows
        ]))
        return 0
    for _d, name, local, pub, cand in rows:
        tag = "RELEASE CANDIDATE" if cand else "re-certify only"
        print(f"{name}: local {local}, published {pub or '—'} → {tag}")
    return 0


def cmd_guard(args) -> int:
    d = PROVIDERS_DIR / args.provider
    if not (d / "Cargo.toml").exists():
        print(f"no such provider: {args.provider}", file=sys.stderr)
        return 2
    fails = guard(d)
    if fails:
        for f in fails:
            print(f"✗ {args.provider}: {f}", file=sys.stderr)
        return 1
    print(f"✓ {args.provider}: guards pass")
    return 0


def cmd_compat(args) -> int:
    certified = {}
    for item in args.certified or []:
        name, _, core = item.partition("@")
        if not core:
            d = next((d for d in providers() if manifest_field(d / "Cargo.toml", "name") == name), None)
            core = (core_floor(d / "Cargo.toml") if d else None) or "unknown"
        certified.setdefault(name, []).append(core)
    if args.verdicts:
        for name, cores in certified_cores(read_verdicts(Path(args.verdicts))).items():
            certified.setdefault(name, []).extend(cores)
    write_compat(args.wave, certified)
    return 0


def cmd_matrix(args) -> int:
    try:
        rows = matrix_rows()
    except ValueError as e:
        print(f"matrix: {e}", file=sys.stderr)
        return 1
    if args.json:
        print(json.dumps(rows))
        return 0
    for r in rows:
        target = r["wasm_target"] or "host"
        services = ", ".join(r["services"]) or "none"
        tag = "candidate" if r["candidate"] else "re-certify only"
        core = f"core {r['core']}" if r["core"] else f"no core: {r['core_error']}"
        print(f"{r['name']} {r['version']} [{core}] ({r['runtime']}, {target}; "
              f"services: {services}) -> {tag}")
    return 0


def cmd_boundary(args) -> int:
    d = PROVIDERS_DIR / args.provider
    if not (d / "Cargo.toml").exists():
        print(f"no such provider: {args.provider}", file=sys.stderr)
        return 2
    fails = boundary(d)
    for f in fails:
        print(f"✗ {args.provider}: {f}", file=sys.stderr)
    if not fails:
        print(f"✓ {args.provider}: builds as committed, core and support crates from crates.io")
    return 1 if fails else 0


def cmd_pin_core(args) -> int:
    d = PROVIDERS_DIR / args.provider
    if not (d / "Cargo.toml").exists():
        print(f"no such provider: {args.provider}", file=sys.stderr)
        return 2
    fails = boundary(d)
    for folder in (d, d / "certify"):
        if not fails and (folder / "Cargo.toml").exists():
            fails += pin_core(folder, args.core)
    for f in fails:
        print(f"✗ {args.provider}: core {args.core}: {f}", file=sys.stderr)
    if fails:
        return 1
    for folder in (d, d / "certify"):
        if (folder / "Cargo.lock").exists():
            got = ", ".join(f"{n} {v}" for n, v in lock_core_packages((folder / "Cargo.lock").read_text()))
            print(f"✓ {folder.relative_to(REPO)}: {got or 'no core crates'}")
    return 0


def cmd_gate(args) -> int:
    verdicts = read_verdicts(Path(args.verdicts), json.loads(args.matrix))
    rows = gate_rows(verdicts)
    print(json.dumps(rows))
    # On stderr: stdout is the publish matrix.
    for name, v in sorted(verdicts.items()):
        if v.get("candidate") and not v.get("certified"):
            print(f"::warning::{name} is {provider_state(v)}", file=sys.stderr)
    return 0


def cmd_support(args) -> int:
    rows = support_rows()
    if args.candidates:
        rows = [r for r in rows if r["candidate"]]
    if args.json:
        print(json.dumps(rows))
        return 0
    for r in rows:
        tag = "candidate" if r["candidate"] else "on crates.io"
        print(f"{r['name']} {r['version']} (support crate) -> {tag}")
    return 0


def provider_arg(name):
    d = PROVIDERS_DIR / name
    if not (d / "Cargo.toml").exists():
        print(f"no such provider: {name}", file=sys.stderr)
        return None
    return d


def cmd_support_patch(args) -> int:
    d = provider_arg(args.provider)
    if d is None:
        return 2
    try:
        patched = support_patch(d, Path(args.cargo_config))
    except ValueError as e:
        print(f"✗ {args.provider}: {e}", file=sys.stderr)
        return 1
    for n, v in patched:
        print(f"{args.provider}: {n} {v} from its folder (not on crates.io)", file=sys.stderr)
    # stdout: what the verdict names, empty when the leg uses crates.io only.
    print(", ".join(f"{n} {v}" for n, v in patched))
    return 0


def cmd_support_check(args) -> int:
    d = provider_arg(args.provider)
    if d is None:
        return 2
    fails = support_check(d)
    for f in fails:
        print(f"✗ {args.provider}: {f}", file=sys.stderr)
    if not fails:
        got = ", ".join(f"{n} {v}" for _, n, v in support_deps(d)) or "none"
        print(f"✓ {args.provider}: support crates on crates.io: {got}")
    return 1 if fails else 0


def cmd_support_wait(args) -> int:
    if support_wait(args.crate, args.version, timeout=args.timeout):
        print(f"✓ {args.crate} {args.version} is in the crates.io index")
        return 0
    print(f"✗ {args.crate} {args.version} not in the crates.io index after {args.timeout:.0f}s",
          file=sys.stderr)
    return 1


def cmd_dev_patch(args) -> int:
    print(dev_patch(args.action))
    return 0


def cmd_notes(args) -> int:
    d = Path(args.verdicts)
    verdicts = read_verdicts(d, json.loads(args.matrix))
    print(wave_notes(args.wave, verdicts, args.dry_run, read_support_verdicts(d)), end="")
    return 0


def check_runtime_flip(provider_dir: Path, name: str, local: str, recorded: dict) -> list:
    """CLOACINA-T-0920: a provider changing RUNTIME between versions is a
    MAJOR/breaking change — `grants` are enforced on wasm and advisory on native,
    so the flip silently rewrites every consumer's trust posture.

    Compares the crate's current runtime against the last COMPAT.toml row. A flip
    is allowed only alongside a MAJOR version bump. Returns a list of failures.
    """
    prev = recorded.get(name)
    if not prev or "runtime" not in prev:
        return []  # never recorded (or a pre-T-0920 row) — nothing to diff against
    was, now = prev["runtime"], provider_runtime(provider_dir / "Cargo.toml")
    if was == now:
        return []
    old_major = prev.get("version", "0").split(".")[0]
    new_major = local.split(".")[0]
    if old_major == new_major:
        return [
            (f"runtime changed {was} → {now} without a MAJOR bump "
            f"(v{prev.get('version')} → v{local}). Grants are ENFORCED on wasm and "
            f"ADVISORY on native: this silently rewrites every consumer's trust "
            f"posture. Bump the major version and say so in the CHANGELOG "
            f"(see providers/PROVIDERS.md)")
        ]
    print(f"  note: {name} runtime {was} → {now} across a MAJOR bump — allowed, "
          f"consumers must re-pin `runtime = \"{now}\"`")
    return []


def cmd_pr_check(args) -> int:
    bad = 0
    changed = changed_providers(args.base)
    if not changed:
        print("pr-check: no provider source changes")
        return 0
    recorded = compat_latest()
    for d in changed:
        name = manifest_field(d / "Cargo.toml", "name")
        local = manifest_field(d / "Cargo.toml", "version")
        published = crates_io_version(name)
        for fail in check_runtime_flip(d, name, local, recorded):
            print(f"✗ {name}: {fail}", file=sys.stderr)
            bad += 1
        if local == published:
            print(
                f"✗ {name}: src changed but version {local} == published — "
                "bump the version and add a CHANGELOG entry "
                "(config-schema changes are breaking; see providers/PROVIDERS.md)",
                file=sys.stderr,
            )
            bad += 1
            continue
        changelog = d / "CHANGELOG.md"
        if not changelog.exists() or not re.search(
            rf"^##\s*\[{re.escape(local)}\]", changelog.read_text(), re.MULTILINE
        ):
            print(f"✗ {name}: no CHANGELOG entry for [{local}]", file=sys.stderr)
            bad += 1
        else:
            print(f"✓ {name}: {published or '—'} → {local} with changelog entry")
    return 1 if bad else 0


def main(argv) -> int:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("classify")
    c.add_argument("--json", action="store_true")
    g = sub.add_parser("guard")
    g.add_argument("provider")
    co = sub.add_parser("compat")
    co.add_argument("--wave", required=True)
    co.add_argument("--certified", nargs="*")
    co.add_argument("--verdicts", help="folder of the verdict files of the wave legs")
    pc = sub.add_parser("pr-check")
    pc.add_argument("--base", required=True)
    m = sub.add_parser("matrix")
    m.add_argument("--json", action="store_true")
    b = sub.add_parser("boundary")
    b.add_argument("provider")
    dp = sub.add_parser("dev-patch")
    dp.add_argument("action", choices=["on", "off", "status"])
    pin = sub.add_parser("pin-core")
    pin.add_argument("provider")
    pin.add_argument("core", help="the core minor, e.g. 0.13")
    gt = sub.add_parser("gate")
    gt.add_argument("--verdicts", required=True)
    gt.add_argument("--matrix", required=True, help="the legs of the wave (`matrix --json`)")
    n = sub.add_parser("notes")
    n.add_argument("--wave", required=True)
    n.add_argument("--verdicts", required=True)
    n.add_argument("--matrix", required=True, help="the legs of the wave (`matrix --json`)")
    n.add_argument("--dry-run", action="store_true")
    su = sub.add_parser("support")
    su.add_argument("--json", action="store_true")
    su.add_argument("--candidates", action="store_true", help="only the support crates to publish")
    sp = sub.add_parser("support-patch")
    sp.add_argument("provider")
    sp.add_argument("--cargo-config", required=True, help="the cargo config of the runner")
    sc = sub.add_parser("support-check")
    sc.add_argument("provider")
    sw = sub.add_parser("support-wait")
    sw.add_argument("crate")
    sw.add_argument("version")
    sw.add_argument("--timeout", type=float, default=900)
    args = ap.parse_args(argv)
    return {"classify": cmd_classify, "guard": cmd_guard,
            "compat": cmd_compat, "pr-check": cmd_pr_check,
            "matrix": cmd_matrix, "boundary": cmd_boundary,
            "dev-patch": cmd_dev_patch, "notes": cmd_notes,
            "pin-core": cmd_pin_core, "gate": cmd_gate,
            "support": cmd_support, "support-patch": cmd_support_patch,
            "support-check": cmd_support_check, "support-wait": cmd_support_wait}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
