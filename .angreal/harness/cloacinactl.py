"""Run `cloacinactl`, and wait for what it reports."""

from __future__ import annotations

import json
import os
import subprocess
from collections.abc import Collection
from pathlib import Path

from .binaries import binary
from .paths import REPO_ROOT
from .waits import wait_until

# The statuses of an execution that ended.
ENDED = frozenset({"Completed", "Failed", "Cancelled"})


def cloacinactl(
    home: Path, *args: str, check: bool = True, env: dict | None = None, tenant: str | None = None
) -> tuple[int, str, str]:
    """Run `cloacinactl` with the configuration in `home`. Returns the exit
    code, stdout and stderr. An exit code that is not 0 raises, unless `check`
    is False. `tenant` puts `--tenant` before the command."""
    scope = ["--tenant", tenant] if tenant else []
    command = [binary("cloacinactl"), "--home", str(home), *scope, *args]
    done = subprocess.run(
        command, cwd=REPO_ROOT, capture_output=True, text=True, env=env or os.environ.copy(), check=False
    )
    if check and done.returncode != 0:
        raise AssertionError(
            f"{' '.join(command)} exited {done.returncode}\nSTDOUT:\n{done.stdout}\nSTDERR:\n{done.stderr}"
        )
    return done.returncode, done.stdout, done.stderr


def set_profile(home: Path, server_url: str, api_key: str, compiler_addr: str | None = None) -> None:
    """Make the server the default profile of `home`. `compiler_addr`: the
    address that `cloacinactl status` asks for the compiler."""
    cloacinactl(home, "config", "profile", "set", "local", server_url, "--api-key", api_key, "--default")
    if compiler_addr:
        cloacinactl(home, "config", "set", "compiler.local_addr", compiler_addr)


def last_line(output: str) -> str:
    """The last line of an output, or an empty text."""
    lines = output.strip().splitlines()
    return lines[-1].strip() if lines else ""


def upload_package(home: Path, package_dir: Path, tenant: str | None = None) -> str:
    """Pack and upload the folder of a package. Returns the id of the package."""
    archive = home / f"{package_dir.name}.cloacina"
    cloacinactl(home, "package", "pack", str(package_dir), "--out", str(archive), tenant=tenant)
    _, out, _ = cloacinactl(home, "package", "upload", str(archive), tenant=tenant)
    package_id = last_line(out)
    if len(package_id) < 32:
        raise AssertionError(f"upload didn't print a package id; got: {out!r}")
    return package_id


def _json_object(output: str) -> dict:
    try:
        value = json.loads(output)
    except json.JSONDecodeError:
        return {}
    return value if isinstance(value, dict) else {}


def wait_build(
    home: Path,
    package_id: str,
    expected: Collection[str] = ("success", "failed"),
    timeout_s: float = 120.0,
    interval_s: float = 1.0,
    check: bool = True,
    tenant: str | None = None,
) -> dict:
    """Wait until the build status of a package is in `expected`. Returns what
    `package inspect` says. `check=False` tries again after a call that failed."""
    body: dict = {}

    def ready() -> bool:
        nonlocal body
        _, out, _ = cloacinactl(home, "-o", "json", "package", "inspect", package_id, check=check, tenant=tenant)
        body = _json_object(out) or body
        return body.get("build_status") in expected

    if not wait_until(ready, timeout_s, interval_s):
        raise AssertionError(
            f"build_status for {package_id} never reached {sorted(expected)} within {timeout_s:g}s; "
            f"last body: {json.dumps(body, indent=2)}"
        )
    return body


def require_build(
    home: Path,
    package_id: str,
    timeout_s: float = 120.0,
    interval_s: float = 1.0,
    check: bool = True,
    tenant: str | None = None,
) -> dict:
    """`wait_build`, but raise with the build error when the build failed."""
    body = wait_build(home, package_id, timeout_s=timeout_s, interval_s=interval_s, check=check, tenant=tenant)
    if body.get("build_status") != "success":
        raise AssertionError(f"the build of {package_id} failed: {json.dumps(body, indent=2)}")
    return body


def execution_id_of(output: str) -> str | None:
    """The execution id that `workflow run` printed: a JSON object, or a line
    with the id only. None when there is no id."""
    found = _json_object(output).get("execution_id") or last_line(output)
    return found if isinstance(found, str) and len(found) >= 32 else None


def start_workflow(
    home: Path, workflow: str, context: dict | None = None, tenant: str | None = None
) -> tuple[str | None, str]:
    """Run `workflow run` one time. Returns the execution id, or None, and the
    error text."""
    extra = []
    if context is not None:
        path = home / f"run-context-{workflow}.json"
        path.write_text(json.dumps(context))
        extra = ["--context", str(path)]
    code, out, err = cloacinactl(
        home, "-o", "json", "workflow", "run", workflow, *extra, check=False, tenant=tenant
    )
    return (execution_id_of(out) if code == 0 else None), err.strip() or out.strip()


def run_workflow(
    home: Path,
    workflow: str,
    timeout_s: float = 120.0,
    context: dict | None = None,
    tenant: str | None = None,
) -> str:
    """Run a workflow when the server has loaded it. Returns the execution id.

    A server loads a package some time after its build, and answers 404 until
    then, so this function tries again. Give `context` for a workflow with
    required parameters: the server refuses a run with none, and this function
    then waits for nothing (CLOACINA-T-0927).
    """
    error = ""

    def accepted() -> str | None:
        nonlocal error
        execution_id, error = start_workflow(home, workflow, context, tenant)
        return execution_id

    execution_id = wait_until(accepted, timeout_s, interval_s=2.0)
    if not execution_id:
        raise AssertionError(
            f"workflow run {workflow} never succeeded within {timeout_s:g}s; last error: {error}"
        )
    return execution_id


def execution_status(home: Path, execution_id: str, check: bool = True, tenant: str | None = None) -> str | None:
    """The status of an execution, or None when the answer has none."""
    _, out, _ = cloacinactl(home, "-o", "json", "execution", "status", execution_id, check=check, tenant=tenant)
    return _json_object(out).get("status")


def wait_execution(
    home: Path,
    execution_id: str,
    expected: Collection[str] = ENDED,
    timeout_s: float = 60.0,
    interval_s: float = 1.0,
    check: bool = True,
    tenant: str | None = None,
) -> str:
    """Wait until the status of an execution is in `expected`. Returns the status."""
    status: str | None = None

    def ready() -> bool:
        nonlocal status
        status = execution_status(home, execution_id, check, tenant)
        return status in expected

    if not wait_until(ready, timeout_s, interval_s):
        raise AssertionError(f"execution {execution_id} never reached {sorted(expected)}; last: {status!r}")
    return status
