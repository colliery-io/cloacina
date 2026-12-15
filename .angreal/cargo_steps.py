"""Steps of `angreal check`: run one cargo command with a time limit, and
remove the `target/` folder of a project.

These functions do not import angreal, so the tests can import them.
"""

from __future__ import annotations

import shutil
import subprocess
import time
from pathlib import Path

# The time limit of one cargo command, in minutes. A cold build of an example
# compiles the cloacina crate into the example's own `target/`, and
# `all-crates` runs several builds at the same time. Builds of the large
# projects take more than 5 minutes under that load.
DEFAULT_TIMEOUT_MINUTES = 30

# The start of the error text of a command that did not finish in time.
TIMEOUT_PREFIX = "TIMEOUT:"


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
