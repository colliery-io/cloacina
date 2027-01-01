"""lint clippy — cargo clippy across the workspace."""

import subprocess

import angreal  # type: ignore
from harness.paths import REPO_ROOT

lint = angreal.command_group(name="lint", about="format, clippy, workflow and credential-logging guards")


@lint()
@angreal.command(
    name="clippy",
    about="run cargo clippy across the workspace",
    when_to_use=["pre-commit", "CI validation", "surface code quality issues"],
    when_not_to_use=["runtime testing"],
)
@angreal.argument(
    name="deny_warnings",
    long="deny-warnings",
    help="treat warnings as errors (-D warnings)",
    takes_value=False,
    is_flag=True,
)
def clippy(deny_warnings=False):
    """Run clippy with all features, then with each backend alone as CI does."""
    one_backend = ["-p", "cloacina", "-p", "cloacina-python", "--no-default-features"]
    for selection in (
        ["--all-targets", "--all-features"],
        [*one_backend, "--features", "sqlite,macros"],
        [*one_backend, "--features", "postgres,macros"],
    ):
        cmd = ["cargo", "clippy", *selection]
        if deny_warnings:
            cmd += ["--", "-D", "warnings"]
        returncode = subprocess.run(cmd, cwd=REPO_ROOT, check=False).returncode
        if returncode:
            return returncode
    return 0
