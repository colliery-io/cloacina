"""Host processes, their ports and their logs."""

from __future__ import annotations

import re
import shutil
import signal
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

from .paths import REPO_ROOT

_ANSI = re.compile(r"\x1b\[[0-9;]*m")


def require_tool(tool: str, hint: str) -> None:
    """End the lane with exit code 2 when `tool` is not on PATH."""
    if shutil.which(tool) is None:
        print(f"error: required tool '{tool}' not found on $PATH\nhint: {hint}", file=sys.stderr)
        sys.exit(2)


def run(cmd: Sequence, env: dict | None = None, check: bool = True, capture: bool = False,
        quiet: bool = False, cwd: Path = REPO_ROOT) -> subprocess.CompletedProcess:
    """Print a command, and run it to its end. `capture` gives its output to
    the caller. `quiet` drops its stdout and still shows its stderr."""
    print("$ " + " ".join(str(part) for part in cmd), flush=True)
    stdout = subprocess.PIPE if capture else subprocess.DEVNULL if quiet else None
    stderr = subprocess.PIPE if capture else None
    return subprocess.run(cmd, env=env, check=check, cwd=str(cwd), stdout=stdout, stderr=stderr, text=True)


def port_is_free(port: int) -> bool:
    """True when no process listens on the TCP port."""
    listeners = subprocess.run(
        ["lsof", f"-iTCP:{port}", "-sTCP:LISTEN"], capture_output=True, text=True, check=False
    )
    return listeners.returncode != 0 or not listeners.stdout.strip()


def require_free_ports(*ports: int) -> None:
    """Raise when a process listens on one of the ports."""
    for port in ports:
        if not port_is_free(port):
            raise RuntimeError(f"port {port} is already in use — kill the stale process before re-running.")


def spawn(argv: Sequence[str], log: Path, env: dict | None = None, cwd: Path = REPO_ROOT) -> subprocess.Popen:
    """Start a process that writes its stdout and stderr to `log`."""
    with open(log, "wb") as file:
        return subprocess.Popen([str(arg) for arg in argv], cwd=cwd, stdout=file, stderr=subprocess.STDOUT, env=env)


def stop_process(proc: subprocess.Popen | None, timeout_s: float = 10.0, sig: int = signal.SIGTERM) -> None:
    """Stop a process: `sig` first, and SIGKILL when it still runs after
    `timeout_s`. None, or a process that ended, is no error."""
    if proc is None or proc.poll() is not None:
        return
    proc.send_signal(sig)
    try:
        proc.wait(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def without_colours(text: str) -> str:
    """The text with its terminal colour codes removed."""
    return _ANSI.sub("", text)


def log_text(log: Path) -> str:
    """The text of a log with no terminal colour codes."""
    return without_colours(log.read_text(errors="replace"))


def print_log_tails(*logs: Path, lines: int = 80) -> None:
    """Print the end of each log that exists, so a CI transcript has it."""
    for log in logs:
        if log.exists():
            print(f"\n---- last {lines} lines of {log.name} ----")
            print("\n".join(log_text(log).splitlines()[-lines:]))
