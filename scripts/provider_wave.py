#!/usr/bin/env python3
"""
CLOACI-T-0872 — provider release WAVE orchestration.

Providers version independently of core (ADR A-0010) and release in WAVES:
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
    python scripts/provider_wave.py notes --wave <wave-id> --verdicts <dir> [--dry-run]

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
`boundary` fails when it is on or a manifest has a path dep on `crates/`.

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
import urllib.request
from pathlib import Path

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
    providers."""
    out = []
    for d in sorted(PROVIDERS_DIR.iterdir()):
        if d.is_dir() and d.name.startswith(PROVIDER_PREFIX) and (d / "Cargo.toml").exists():
            out.append(d)
    return out


def manifest_field(cargo_toml: Path, field: str):
    m = re.search(rf'^{field}\s*=\s*"([^"]+)"', cargo_toml.read_text(), re.MULTILINE)
    return m.group(1) if m else None


def crates_io_version(name: str):
    """Newest published version on crates.io, or None if never published."""
    url = f"https://crates.io/api/v1/crates/{name}"
    req = urllib.request.Request(url, headers={"User-Agent": UA})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            data = json.load(r)
        return data["crate"]["newest_version"]
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise


def core_pin(cargo_toml: Path):
    """The provider's cloacina-constructor-contract pin — its certified-core claim.
    Reads the string form (`= "0.13"`) and the table form
    (`= { version = "0.13", features = [..] }`). A path dep has no pin."""
    text = cargo_toml.read_text()
    m = re.search(
        r'^cloacina-constructor-contract\s*=\s*"=?\s*([\d.]+)"', text, re.MULTILINE
    )
    if m:
        return m.group(1)
    m = re.search(r"^cloacina-constructor-contract\s*=\s*\{([^}]*)\}", text, re.MULTILINE)
    if m and not re.search(r"\bpath\s*=", m.group(1)):
        v = re.search(r'\bversion\s*=\s*"=?\s*([\d.]+)"', m.group(1))
        if v:
            return v.group(1)
    return None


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

    CLOACI-T-0920: this is a load-bearing part of a provider's contract, not just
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


def compat_rows():
    """Parse providers/COMPAT.toml into {name: {key: value}}. Tolerant of rows
    written before a key existed (e.g. pre-T-0920 rows have no `runtime`)."""
    rows = {}
    if not COMPAT.exists():
        return rows
    for block in COMPAT.read_text().split("[[provider]]")[1:]:
        kv = dict(re.findall(r'^(\w+)\s*=\s*"([^"]*)"', block, re.MULTILINE))
        if "name" in kv:
            rows[kv["name"]] = kv
    return rows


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

    if core_pin(cargo) is None:
        fails.append("no cloacina-constructor-contract version pin found")

    return fails


def write_compat(wave_id: str, certified: set):
    """Regenerate providers/COMPAT.toml. `certified` = provider names whose
    certify harness passed THIS wave; others keep the claim they last earned
    (their existing row is preserved with its old wave id)."""
    old = compat_rows()

    lines = [
        "# GENERATED by scripts/provider_wave.py (CLOACI-T-0872) — the tested set.",
        "# A row is a MACHINE-EARNED claim: this provider version passed its",
        "# certify/ harness (core resolved from crates.io) in the named wave.",
        "# Do not hand-edit rows; hand-edits are lies about test evidence.",
        "#",
        "# `runtime` is part of the claim (CLOACI-T-0920): grants are ENFORCED on",
        "# wasm and ADVISORY on native, so changing it is a MAJOR/breaking change.",
        "# `pr-check` diffs this field against the crate and fails an unbumped flip.",
        "",
    ]
    for d in providers():
        name = manifest_field(d / "Cargo.toml", "name")
        version = manifest_field(d / "Cargo.toml", "version")
        core = core_pin(d / "Cargo.toml") or "unknown"
        runtime = provider_runtime(d / "Cargo.toml")
        if name in certified:
            row = (version, core, wave_id, runtime)
        elif name in old:
            prev = old[name]
            # Preserve the previously EARNED claim verbatim, including the runtime
            # it was certified at (an uncertified flip must not launder itself into
            # the record by regenerating the file).
            row = (
                prev.get("version", version),
                prev.get("certified_core", core),
                prev.get("wave", "never-certified"),
                prev.get("runtime", runtime),
            )
        else:
            row = (version, core, "never-certified", runtime)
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
    print(f"wrote {COMPAT.relative_to(REPO)} (wave {wave_id}, certified: {sorted(certified) or '—'})")


def changed_providers(base: str):
    """Provider dirs whose src/ or Cargo.toml changed relative to `base`."""
    diff = subprocess.run(
        ["git", "diff", "--name-only", f"{base}...HEAD"],
        cwd=REPO, capture_output=True, text=True, check=True,
    ).stdout.splitlines()
    hit = set()
    for f in diff:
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
    resolve core from crates.io, as committed. Returns the failures."""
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
    return fails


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


def matrix_rows(published_lookup=crates_io_version) -> list:
    """One row per provider: what its wave leg needs."""
    rows = []
    for d in providers():
        cargo = d / "Cargo.toml"
        name = manifest_field(cargo, "name")
        local = manifest_field(cargo, "version")
        published = published_lookup(name)
        rows.append({
            "dir": d.name,
            "name": name,
            "version": local,
            "published": published or "",
            "candidate": local != published,
            "runtime": provider_runtime(cargo),
            "wasm_target": wasm_target(cargo) or "",
            "services": certify_services(cargo),
        })
    return rows


# The state of a provider in a wave, from its verdicts.
def provider_state(v) -> str:
    if v is None:
        return "left out: the wave leg wrote no verdict"
    if not v.get("certified"):
        return f"left out: {v.get('failed_step') or 'certify'} failed"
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


def read_verdicts(verdict_dir: Path) -> dict:
    """{provider name: verdict} from the `*.json` verdict files of the legs.
    A certify verdict comes first; a publish verdict (`"stage": "publish"`)
    then sets `published`."""
    files = [json.loads(f.read_text()) for f in sorted(Path(verdict_dir).rglob("*.json"))]
    out = {}
    for v in sorted(files, key=lambda v: v.get("stage") == "publish"):
        out.setdefault(v["name"], {}).update(v)
    return out


def wave_notes(wave_id: str, verdicts: dict, dry_run: bool) -> str:
    lines = [
        f"## Provider wave {wave_id}" + (" (dry run: nothing published)" if dry_run else ""),
        "",
        "| Provider | Version | Runtime | State |",
        "|---|---|---|---|",
    ]
    for d in providers():
        cargo = d / "Cargo.toml"
        name = manifest_field(cargo, "name")
        v = verdicts.get(name)
        version = (v or {}).get("version") or manifest_field(cargo, "version")
        lines.append(f"| `{name}` | {version} | {provider_runtime(cargo)} | {provider_state(v)} |")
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
    certified = set(args.certified or [])
    if args.verdicts:
        certified |= {n for n, v in read_verdicts(Path(args.verdicts)).items() if v.get("certified")}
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
        print(f"{r['name']} {r['version']} ({r['runtime']}, {target}; services: {services}) -> {tag}")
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
        print(f"✓ {args.provider}: builds as committed, core from crates.io")
    return 1 if fails else 0


def cmd_dev_patch(args) -> int:
    print(dev_patch(args.action))
    return 0


def cmd_notes(args) -> int:
    print(wave_notes(args.wave, read_verdicts(Path(args.verdicts)), args.dry_run), end="")
    return 0


def check_runtime_flip(provider_dir: Path, name: str, local: str, recorded: dict) -> list:
    """CLOACI-T-0920: a provider changing RUNTIME between versions is a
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
    recorded = compat_rows()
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
    n = sub.add_parser("notes")
    n.add_argument("--wave", required=True)
    n.add_argument("--verdicts", required=True)
    n.add_argument("--dry-run", action="store_true")
    args = ap.parse_args(argv)
    return {"classify": cmd_classify, "guard": cmd_guard,
            "compat": cmd_compat, "pr-check": cmd_pr_check,
            "matrix": cmd_matrix, "boundary": cmd_boundary,
            "dev-patch": cmd_dev_patch, "notes": cmd_notes}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
