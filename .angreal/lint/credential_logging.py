"""lint credential-logging — scan Rust sources for unmasked credential references."""

import subprocess

import angreal  # type: ignore
from harness.paths import REPO_ROOT

lint = angreal.command_group(name="lint", about="format, clippy, workflow and credential-logging guards")


@lint()
@angreal.command(
    name="credential-logging",
    about="scan Rust sources for unmasked credential references in log/print macros (OPS-03 / T-0443)",
    when_to_use=[
        "pre-commit",
        "CI validation",
        "after touching code that handles database URLs or tenant credentials",
    ],
    when_not_to_use=["normal development iteration where no credential-touching code changed"],
)
def credential_logging():
    """Run the credential-logging guard script (scripts/check_credential_logging.py)."""
    script = REPO_ROOT / "scripts" / "check_credential_logging.py"
    if not script.exists():
        print(f"Guard script not found: {script}")
        return 1
    result = subprocess.run(
        ["python3", str(script)],
        cwd=REPO_ROOT,
        check=False,
    )
    return result.returncode
