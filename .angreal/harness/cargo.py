"""Cargo: the toolchain of the lanes, one command with a time limit, the
`target/` folder of a project, and facts from a manifest.

Standard library only, with no TOML library, so that the tests can use it with
any Python 3.9 or later.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import time
from pathlib import Path

from .fixtures import WORKSPACE_MARK
from .paths import REPO_ROOT

# The time limit of one cargo command, in minutes. A cold build of an example
# compiles the cloacina crate into the example's own `target/`, and
# `all-crates` runs several builds at the same time. Builds of the large
# projects take more than 5 minutes under that load.
DEFAULT_TIMEOUT_MINUTES = 30

# The start of the error text of a command that did not finish in time.
TIMEOUT_PREFIX = "TIMEOUT:"

# Test programs of `crates/cloacina/tests` beside `integration`. They use a
# SQLite file and no service, so they belong to the SQLite backend.
EMBEDDED_RUNNER_TESTS = ("sqlite_runner_restart", "trigger_cursor_embedded")


def pin_toolchain() -> None:
    """Make cargo use the toolchain of `rust-toolchain.toml` in each folder.

    The compiler builds packages in staging folders outside the repository,
    where that file does not apply, so cargo there would use the default
    toolchain of the host. The compiler passes RUSTUP_TOOLCHAIN on. A value
    that the caller set stays (CLOACINA-T-0954).
    """
    channel = re.search(
        r'^channel\s*=\s*"([^"]+)"', (REPO_ROOT / "rust-toolchain.toml").read_text(), re.MULTILINE
    )
    if channel:
        os.environ.setdefault("RUSTUP_TOOLCHAIN", channel.group(1))


def run_cargo_command(
    project_path: Path,
    command: list[str],
    timeout_minutes: float = DEFAULT_TIMEOUT_MINUTES,
    program: str = "cargo",
) -> tuple[bool, str, str]:
    """Run `program command` in `project_path`.

    Returns (success, stdout, stderr). When the command does not finish in
    `timeout_minutes`, the command stops, and stderr is one line that starts
    with TIMEOUT_PREFIX.
    """
    try:
        result = subprocess.run(
            [program] + command,
            cwd=project_path,
            capture_output=True,
            text=True,
            timeout=timeout_minutes * 60,
            check=False,
        )
        return result.returncode == 0, result.stdout, result.stderr
    except subprocess.TimeoutExpired:
        return (
            False,
            "",
            f"{TIMEOUT_PREFIX} the command did not finish in {timeout_minutes:g} minutes",
        )
    except Exception as e:
        return False, "", f"Error running command: {e}"


def core_test_commands(
    backend: str, feature_args: list[str], name_filter: str | None = None
) -> list[list[str]]:
    """The cargo commands of the Rust tests of the `cloacina` crate for one
    backend of `angreal test integration`: `postgres` or `sqlite`.

    The first command runs the test program `integration` for the backend.
    The SQLite backend has a second command, for EMBEDDED_RUNNER_TESTS: a test
    program that this task does not run is run by a CI step only, or by
    nothing (CLOACINA-T-1658).
    """
    integration = ["cargo", "test", "-p", "cloacina", "--test", "integration"] + feature_args
    if backend == "postgres":
        integration += ["--", "--test-threads=1", "--nocapture", "--skip", "sqlite"]
    else:
        integration += ["--", "--test-threads=1", "--nocapture", "sqlite"]
    if name_filter:
        integration.append(name_filter)
    commands = [integration]
    if backend == "sqlite":
        embedded = ["cargo", "test", "-p", "cloacina"] + feature_args
        for name in EMBEDDED_RUNNER_TESTS:
            embedded += ["--test", name]
        if name_filter:
            embedded += ["--", name_filter]
        commands.append(embedded)
    return commands


def is_timeout(errors: list[str]) -> bool:
    """Return True when one of the errors is from a command that did not finish in time."""
    return any(error.startswith(TIMEOUT_PREFIX) for error in errors)


def sweep_target(
    project_path: Path, attempts: int = 3, delay_s: float = 1.0
) -> tuple[int, str | None]:
    """Remove the `target/` folder of the project.

    Returns (bytes freed, warning). A removal can fail when a file in the
    folder changes during the removal ("Directory not empty"). Then the
    function tries again, up to `attempts` times. When all attempts fail,
    it returns 0 bytes and a warning. It does not raise.
    """
    target = project_path / "target"
    if not target.is_dir():
        return 0, None
    freed = 0
    for p in target.rglob("*"):
        try:
            if p.is_file() and not p.is_symlink():
                freed += p.stat().st_size
        except OSError:
            continue
    last_error: OSError | None = None
    for attempt in range(attempts):
        try:
            shutil.rmtree(target)
            return freed, None
        except FileNotFoundError:
            return freed, None
        except OSError as e:
            last_error = e
            if attempt + 1 < attempts:
                time.sleep(delay_s)
    return 0, f"could not remove {target}: {last_error}"


def is_template_manifest(project_path: Path) -> bool:
    """True when the project's `Cargo.toml` holds the `__WORKSPACE__`
    placeholder.

    Such a project is a template: a test writes the real workspace path into
    a copy before it builds. Cargo cannot load the template itself.
    """
    try:
        text = (project_path / "Cargo.toml").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    return WORKSPACE_MARK in text


def is_standalone_workspace(project_path: Path, repo_root: Path) -> bool:
    """True when the project at `project_path` declares its own `[workspace]`.

    Such a project builds into its own `target/`, so a task can delete that
    folder after the build. The repo root and a workspace member build into
    the shared `target/` at the repo root: this returns False for them.

    The `[workspace]` header can come after `[package]` (every example puts
    `[package]` first), so the whole manifest is read. `[workspace.*]`
    sub-tables alone do not count.
    """
    try:
        if project_path.resolve() == repo_root.resolve():
            return False
    except OSError:
        return False
    manifest = project_path / "Cargo.toml"
    try:
        text = manifest.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if line == "[workspace]":
            return True
    return False


_CORE_PIN = re.compile(
    r'^(cloacina(?!-provider)[a-z-]*\s*=\s*(?:\{[^}\n]*?version\s*=\s*)?")[^"]+(")', re.MULTILINE
)


def with_core_pins(manifest: str, version: str) -> str:
    """The text of a package manifest with each core crate at the minor of
    `version` (`0.15.0` gives `0.15`), as an author of that release has it."""
    major, minor = version.split(".")[:2]
    text, count = _CORE_PIN.subn(rf"\g<1>{major}.{minor}\g<2>", manifest)
    if count == 0:
        raise ValueError("the manifest names no core crate with a version")
    return text
