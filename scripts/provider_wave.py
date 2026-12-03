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
    python scripts/provider_wave.py core-version
    python scripts/provider_wave.py ship-form <provider-dir-name> --core <X.Y>
    python scripts/provider_wave.py notes --wave <wave-id> --verdicts <dir>

COLLIERY-I-0699 (CLOACINA-T-1345): the wave workflow runs one matrix leg per
provider. `matrix` gives the legs: each `providers/cloacina-provider-*` folder
with a Cargo.toml, with the runtime, WASM target and certify services that its
`[package.metadata.cloacina]` names. `ship-form` changes path deps on
`crates/*` to the released core minor in the checkout of the workflow.
`notes` writes the wave notes from the verdict file of each leg.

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


def core_version() -> str:
    """Major.minor of the workspace version (the core release of this commit)."""
    text = (REPO / "Cargo.toml").read_text()
    m = re.search(r"^\[workspace\.package\](.*?)(?=^\[|\Z)", text, re.MULTILINE | re.DOTALL)
    v = re.search(r'^version\s*=\s*"(\d+)\.(\d+)\.\d+', m.group(1) if m else "", re.MULTILINE)
    if not v:
        raise ValueError("no [workspace.package] version in Cargo.toml")
    return f"{v.group(1)}.{v.group(2)}"


# A dep line whose inline table has `path = "../crates/<name>"` (any depth).
PATH_DEP = re.compile(
    r'^(?P<indent>[ \t]*)(?P<dep>[\w-]+)(?P<eq>\s*=\s*)\{(?P<body>[^}\n]*)\}',
    re.MULTILINE,
)
CORE_PATH = re.compile(r'\s*\bpath\s*=\s*"(?:\.\./)+crates/(?P<crate>[\w-]+)/?"\s*')


def ship_form_text(text: str, core: str, drop_publish: bool = True):
    """Return (new_text, changes): each path dep on `crates/*` becomes a
    `"<core>"` version dep (other keys stay). With `drop_publish`,
    `publish = false` goes."""
    changes = []

    def repl(m):
        body = m.group("body")
        pm = CORE_PATH.search(body)
        if not pm:
            return m.group(0)
        if re.search(r"\bversion\s*=", body):
            # path + version: drop the path, keep the version the author wrote.
            rest = CORE_PATH.sub(" ", body, count=1)
        else:
            rest = CORE_PATH.sub(f' version = "{core}" ', body, count=1)
        parts = [x.strip() for x in rest.split(",") if x.strip()]
        changes.append(f"{m.group('dep')}: path ../crates/{pm.group('crate')} -> {', '.join(parts)}")
        if len(parts) == 1 and parts[0].startswith("version"):
            value = parts[0].split("=", 1)[1].strip()
            return f"{m.group('indent')}{m.group('dep')}{m.group('eq')}{value}"
        return f"{m.group('indent')}{m.group('dep')}{m.group('eq')}{{ {', '.join(parts)} }}"

    new = PATH_DEP.sub(repl, text)
    if not drop_publish:
        return new, changes
    new2 = re.sub(r"^publish\s*=\s*false[ \t]*(#[^\n]*)?\n", "", new, flags=re.MULTILINE)
    if new2 != new:
        changes.append("publish = false removed")
    return new2, changes


def ship_form(provider_dir: Path, core: str) -> list:
    """Put a provider and its certify/ harness in ship form, in place.
    Idempotent. Returns the changes, one line each."""
    if not re.fullmatch(r"\d+\.\d+", core):
        raise ValueError(f"--core must be MAJOR.MINOR, not {core!r}")
    out = []
    for cargo in (provider_dir / "Cargo.toml", provider_dir / "certify" / "Cargo.toml"):
        if not cargo.exists():
            continue
        text = cargo.read_text()
        # The certify harness is never published: it keeps `publish = false`.
        new, changes = ship_form_text(text, core, drop_publish=cargo.parent.name != "certify")
        if new != text:
            cargo.write_text(new)
        out += [f"{cargo.relative_to(REPO)}: {c}" for c in changes]
    return out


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


# The state of a provider in a wave, from its verdict file.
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
    return "certified (no new version)"


def read_verdicts(verdict_dir: Path) -> dict:
    """{provider name: verdict} from the `*.json` verdict files of the legs."""
    out = {}
    for f in sorted(Path(verdict_dir).rglob("*.json")):
        v = json.loads(f.read_text())
        out[v["name"]] = v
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


def cmd_core_version(_args) -> int:
    print(core_version())
    return 0


def cmd_ship_form(args) -> int:
    d = PROVIDERS_DIR / args.provider
    if not (d / "Cargo.toml").exists():
        print(f"no such provider: {args.provider}", file=sys.stderr)
        return 2
    try:
        changes = ship_form(d, args.core)
    except ValueError as e:
        print(f"ship-form: {e}", file=sys.stderr)
        return 2
    for c in changes:
        print(f"  {c}")
    print(f"{args.provider}: ship form against core {args.core} ({len(changes)} changes)")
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
    sub.add_parser("core-version")
    sf = sub.add_parser("ship-form")
    sf.add_argument("provider")
    sf.add_argument("--core", required=True, help="the released core minor, MAJOR.MINOR")
    n = sub.add_parser("notes")
    n.add_argument("--wave", required=True)
    n.add_argument("--verdicts", required=True)
    n.add_argument("--dry-run", action="store_true")
    args = ap.parse_args(argv)
    return {"classify": cmd_classify, "guard": cmd_guard,
            "compat": cmd_compat, "pr-check": cmd_pr_check,
            "matrix": cmd_matrix, "core-version": cmd_core_version,
            "ship-form": cmd_ship_form, "notes": cmd_notes}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
