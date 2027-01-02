"""`cloacina-server` and `cloacina-compiler` as processes on this machine."""

from __future__ import annotations

import subprocess
from pathlib import Path

from .binaries import PACKAGE_TARGET_DIR, binary, compiler_cargo_flags
from .paths import REPO_ROOT
from .processes import spawn
from .waits import require_http

# Tasks run in the server itself, with no agents (CLOACINA-T-1075).
SINGLE_TRUST = "--single-trust"


def server_command(home: Path, database_url: str, bind: str, bootstrap_key: str, *extra: str) -> list[str]:
    """The command of a server on `bind`."""
    return [
        binary("cloacina-server"), *extra,
        "--home", str(home),
        "--database-url", database_url,
        "--bind", bind,
        "--bootstrap-key", bootstrap_key,
    ]


def start_server(
    home: Path,
    database_url: str,
    bind: str,
    bootstrap_key: str,
    *extra: str,
    env: dict | None = None,
    log: str = "server.log",
) -> subprocess.Popen:
    """Start a server that writes to `<home>/<log>`. Use `wait_server` next."""
    return spawn(server_command(home, database_url, bind, bootstrap_key, *extra), home / log, env)


def wait_server(bind: str, proc: subprocess.Popen, timeout_s: float = 30.0) -> None:
    """Wait until the server answers on `/health`."""
    require_http(f"http://{bind}/health", "server", timeout_s, proc)


def start_compiler(
    home: Path,
    database_url: str,
    bind: str,
    *extra: str,
    env: dict | None = None,
    log: str = "compiler.log",
) -> subprocess.Popen:
    """Start a compiler that writes to `<home>/<log>`. Use `wait_compiler` next.

    `extra`: for example `--tenant-schema <tenant>`, because a compiler builds
    the packages of `public` only, or `--dev-workspace <checkout>`, which gives
    the local crates to a package with crates.io version dependencies.

    A staged fixture names the crates of this checkout, and other fixtures
    staged in `home`, by their absolute path. So the compiler allows both
    folders (CLOACINA-T-1728).
    """
    PACKAGE_TARGET_DIR.mkdir(parents=True, exist_ok=True)
    return spawn(
        [
            binary("cloacina-compiler"),
            "--home", str(home),
            "--database-url", database_url,
            "--bind", bind,
            "--poll-interval-ms", "500",
            "--cargo-target-dir", str(PACKAGE_TARGET_DIR),
            *compiler_cargo_flags(),
            "--allow-local-path", str(REPO_ROOT),
            "--allow-local-path", str(home),
            *extra,
        ],
        home / log,
        env,
    )


def wait_compiler(bind: str, proc: subprocess.Popen, timeout_s: float = 60.0) -> None:
    """Wait until the compiler answers on `/health`."""
    require_http(f"http://{bind}/health", "compiler", timeout_s, proc)
