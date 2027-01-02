"""lint all — fmt check, clippy, credential-logging and the workflows in one pass."""

import angreal  # type: ignore

from .clippy import clippy
from .credential_logging import credential_logging
from .fmt import fmt
from .workflows import workflows

lint = angreal.command_group(name="lint", about="format, clippy, workflow and credential-logging guards")


@lint()
@angreal.command(
    name="all",
    about="run fmt --check, clippy, credential-logging and the workflow check",
    when_to_use=["pre-commit", "CI validation", "before opening a PR"],
    when_not_to_use=["iterating on a single file"],
)
def all():
    """Run every lint. Fail-fast — exits non-zero on first failure."""
    for name, fn, kwargs in (
        ("fmt --check", fmt, {"check": True}),
        ("clippy", clippy, {"deny_warnings": True}),
        ("credential-logging", credential_logging, {}),
        ("workflows", workflows, {}),
    ):
        print(f"\n=== lint: {name} ===")
        rc = fn(**kwargs)
        if rc:
            raise RuntimeError(f"lint {name} failed (exit {rc})")
    print("\nAll lints passed.")
