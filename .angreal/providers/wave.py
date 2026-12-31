"""
CLOACINA-T-0872 — provider wave front door.

`angreal providers check` — classify every provider against crates.io and run
the candidate guards locally (what the wave will enforce).

`angreal providers wave` — pre-flight a wave: classify, guard all candidates,
preview the compat outcome, then print the exact tag commands. The tag push
itself stays a HUMAN step (same convention as core's `release bump`).
"""

import json
import subprocess
import sys
from datetime import UTC, datetime

import angreal  # type: ignore
from harness.paths import REPO_ROOT

SCRIPT = REPO_ROOT / "scripts" / "provider_wave.py"

providers = angreal.command_group(name="providers", about="first-party provider wave tooling (T-0872)")


def _wave(*args) -> int:
    return subprocess.run([sys.executable, str(SCRIPT), *args], cwd=REPO_ROOT, check=False).returncode


def _classified() -> list:
    """One row for each provider, with `candidate` true when the wave publishes it."""
    out = subprocess.run(
        [sys.executable, str(SCRIPT), "classify", "--json"],
        cwd=REPO_ROOT, capture_output=True, text=True, check=False,
    )
    return json.loads(out.stdout or "[]")


@providers()
@angreal.command(name="check", about="classify providers vs crates.io + run candidate guards")
def check():
    rc = _wave("classify")
    worst = rc
    for row in _classified():
        if row["candidate"]:
            worst = max(worst, _wave("guard", row["dir"]))
    return worst


@providers()
@angreal.command(name="wave", about="pre-flight a wave and print the tag commands (tag push stays human)")
def wave():
    print("== classify ==")
    if _wave("classify") != 0:
        return 1
    rows = _classified()
    candidates = [r for r in rows if r["candidate"]]
    print("\n== build boundary ==")
    failed = 0
    for r in rows:
        failed = max(failed, _wave("boundary", r["dir"]))
    print("\n== guards (candidates) ==")
    for r in candidates:
        failed = max(failed, _wave("guard", r["dir"]))
    if failed:
        print("\nchecks FAILED — fix the above before cutting a wave", file=sys.stderr)
        return 1

    wave_id = datetime.now(UTC).strftime("%Y.%m")
    tag = f"providers-v{wave_id}"
    print("\n== ready ==")
    print(f"candidates: {[r['name'] for r in candidates] or 'none (re-certify-only wave)'}")
    print("\nCut the wave (human step):")
    print(f"  git tag {tag} && git push origin {tag}")
    print(f"(already used {tag}? bump with a .N suffix: {tag}.2)")
    return 0
