"""
Utility functions for Cloacina development.
"""

import logging
import os
import subprocess
import sys
from pathlib import Path

import angreal  # type: ignore
from harness.postgres import run_database

PROJECT_ROOT = Path(angreal.get_root())

# Set up logging
logging.basicConfig(level=logging.DEBUG)
logger = logging.getLogger(__name__)

def prebuilt_binaries(*names, profile="debug"):
    """True when the job got the binaries from one build job (CLOACINA-T-1374).

    In CI the job `Debug Binaries` builds cloacina-server, cloacina-compiler,
    cloacinactl and cloacina-agent one time for a run. A job that downloads
    them sets `CLOACINA_PREBUILT_BINARIES=1`, and a task then does not run
    `cargo build` for them. Each name must be a file in `target/<profile>/`:
    a missing one stops the task. Without the variable this returns False
    and the task builds, as on a development machine.
    """
    if os.environ.get("CLOACINA_PREBUILT_BINARIES") != "1" or profile != "debug":
        return False
    root = PROJECT_ROOT.parent
    missing = [n for n in names if not (root / "target" / profile / n).is_file()]
    if missing:
        raise RuntimeError(
            "CLOACINA_PREBUILT_BINARIES=1, but target/"
            f"{profile} has no {', '.join(missing)}"
        )
    print(f"Prebuilt binaries (no cargo build): {', '.join(names)}", flush=True)
    return True


class FileOperationError(Exception):
    """Raised when file operations fail."""

def write_file_safe(file_path: Path, content: str, backup: bool = True) -> None:
    """Safely write content to a file, optionally backing up existing content.

    Args:
        file_path: Path to write to
        content: Content to write
        backup: Whether to backup existing file
    """
    try:
        if backup and file_path.exists():
            backup_path = file_path.with_suffix(file_path.suffix + ".bak")
            file_path.rename(backup_path)

        file_path.write_text(content)
    except Exception as e:
        raise FileOperationError(f"Failed to write file {file_path}: {e}")

def get_workspace_version() -> str:
    """Get version from workspace's Cargo.toml.

    Returns:
        Version string from Cargo.toml

    Raises:
        FileOperationError: If Cargo.toml not found or version cannot be extracted
    """
    cargo_toml = Path("Cargo.toml")
    if not cargo_toml.exists():
        raise FileOperationError("Cargo.toml not found")

    try:
        content = cargo_toml.read_text()
        version_line = next(line for line in content.splitlines() if line.startswith("version ="))
        version = version_line.split("=")[1].strip().strip('"')
        return version
    except Exception as e:
        raise FileOperationError(f"Failed to extract version from Cargo.toml: {e}")

def run_cargo_command(cwd, command_args, check=True, env=None):
    """Run a cargo command in the specified directory.

    Args:
        cwd: Working directory to run the command in
        command_args: List of arguments to pass to cargo
        check: Whether to check the return code (default: True)
        env: Optional environment dict (default: inherit the parent env)

    Returns:
        The return code from the command
    """
    try:
        result = subprocess.run(
            ["cargo"] + command_args,
            cwd=str(cwd),
            check=check,
            env=env,
        )
        return result.returncode
    except subprocess.CalledProcessError as e:
        print(f"Command failed with error: {e}", file=sys.stderr)
        return e.returncode

def run_example_or_tutorial(project_root, example_dir, name, is_test=False, binary=None):
    """Run an example or tutorial with consistent setup.

    Args:
        project_root: Root directory of the project
        example_dir: Directory containing the example/tutorial
        name: Name of the example/tutorial for logging
        is_test: Whether to run as a test (default: False)
        binary: Specific binary to run (default: None)

    Returns:
        The return code from the command
    """
    # Check if this is a tutorial (SQLite-based) or other example (potentially PostgreSQL-based)
    is_tutorial = "tutorial" in example_dir

    # Tutorial-06 (multi-tenancy) needs PostgreSQL for the advanced admin demo.
    # Match the real dir name (`06-multi-tenancy`) — the old `"tutorial-06"`
    # probe never matched, so DATABASE_URL was left unset and the tutorial fell
    # back to :5432 while the dev stack publishes :15432 (connection refused).
    needs_postgres = not is_tutorial or "06-multi-tenancy" in example_dir

    if not needs_postgres:
        print(f"Running {name} (SQLite-based, no database setup required)")
        return _cargo_example(project_root / example_dir, name, is_test, binary, None)

    # The examples' own fallback URL is the user-facing port 5432. This run
    # has a database of its own on the dev Postgres.
    with run_database(name, services=()) as database:
        env = {**os.environ, "DATABASE_URL": database.url}
        return _cargo_example(project_root / example_dir, name, is_test, binary, env)


def _cargo_example(example_dir, name, is_test, binary, env):
    """`cargo test` or `cargo run` of one example. Returns the exit code."""
    if is_test:
        return run_cargo_command(example_dir, ["test", name, "--", "--nocapture"], env=env)
    return run_cargo_command(example_dir, ["run", *(["--bin", binary] if binary else [])], env=env)
