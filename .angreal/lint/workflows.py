"""lint workflows — actionlint and shellcheck on the GitHub workflows."""

import angreal  # type: ignore
from harness.actionlint import lint as run_actionlint

lint = angreal.command_group(name="lint", about="format, clippy, workflow and credential-logging guards")


@lint()
@angreal.command(
    name="workflows",
    about="run actionlint and shellcheck on .github/workflows (pinned; the first run downloads them)",
    when_to_use=["after a change to a file in .github/workflows", "before opening a PR"],
    when_not_to_use=["iterating on Rust or Python code only"],
)
def workflows():
    """Run the pinned actionlint, with the pinned shellcheck, on each workflow."""
    return run_actionlint()
