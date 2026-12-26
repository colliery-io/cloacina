"""The cloaca wheel in a virtual environment, for the lanes that run Python."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

from .paths import REPO_ROOT


def install_cloaca(venv_name: str, cargo_features: str | None = None):
    """Build the cloaca wheel and install it in a virtual environment.

    By default the wheel is built with the cloacina-python crate's default
    features (postgres+sqlite+macros). Pass ``cargo_features`` (e.g.
    ``"sqlite,macros"``) to scope the wheel to a specific backend — required
    on the sqlite-only CI lane where libpq has been removed from the runner.
    Returns the VirtualEnv object and the paths of its python and pip.
    """
    from angreal.integrations.venv import VirtualEnv  # type: ignore

    venv_path = REPO_ROOT / venv_name

    # Create test environment
    print("[DEBUG] Step 1: Creating test environment...", flush=True)
    venv = VirtualEnv(path=str(venv_path), now=True)
    print(f"[DEBUG] Step 1 complete: venv at {venv.path}", flush=True)

    python_exe = venv.path / "bin" / "python"
    pip_exe = venv.path / "bin" / "pip3"

    # Install pip and dependencies
    print("[DEBUG] Step 2: Installing pip via ensurepip...", flush=True)
    subprocess.run([str(python_exe), "-m", "ensurepip"], check=True, capture_output=True)
    print("[DEBUG] Step 2 complete", flush=True)

    # Base dependencies for all backends
    print("[DEBUG] Step 3: Installing dependencies...", flush=True)
    # mypy: scenario 35 checks the type stubs (CLOACINA-T-1584).
    deps = ["maturin", "pytest", "pytest-asyncio", "pytest-timeout", "psycopg2-binary", "mypy"]
    subprocess.run([str(pip_exe), "install"] + deps, check=True, capture_output=True)
    print("[DEBUG] Step 3 complete", flush=True)

    # Build and install unified wheel from cloacina-python
    # (pyproject.toml moved there in CLOACINA-T-0529 so the Python bindings
    # stop dragging pyo3 through cloacina core).
    # CLOACINA-T-1374: in CI one job builds the wheel with the default
    # features one time for a run. A job that downloads it sets
    # CLOACINA_PREBUILT_WHEEL_DIR to the folder of the wheel. A wheel with a
    # different feature set (`cargo_features`) is always built here.
    prebuilt_dir = os.environ.get("CLOACINA_PREBUILT_WHEEL_DIR")
    use_prebuilt = bool(prebuilt_dir) and not cargo_features
    print("[DEBUG] Step 4: Building cloaca wheel from cloacina-python...", flush=True)
    crate_dir = REPO_ROOT / "crates" / "cloacina-python"

    if use_prebuilt:
        print(f"[DEBUG] Step 4: prebuilt wheel from {prebuilt_dir} (no maturin build)", flush=True)
    else:
        # Build wheel using maturin (pyproject.toml is in crates/cloacina-python/)
        maturin_exe = venv.path / "bin" / "maturin"
        maturin_cmd = [
            str(maturin_exe), "build",
            "--release",
            "--manylinux", "off",  # skip auditwheel repair (avoids libpq.so resolution)
            # Build against the interpreter that will actually LOAD the wheel.
            #
            # Without this, maturin has no VIRTUAL_ENV (we invoke its binary
            # directly rather than activating the venv) and falls back to
            # discovering a system interpreter. On macOS that is the
            # CommandLineTools Python 3.9 framework, so the extension linked
            # `@rpath/Python3.framework/Versions/3.9/Python3` while the venv ran a
            # different CPython. Two Python runtimes then coexist in one process
            # and the first pyo3 call into the wrong one aborts the interpreter:
            #
            #   Fatal Python error: PyInterpreterState_Get: the function must be
            #   called with the GIL held, but the GIL is released (the current
            #   Python thread state is NULL)
            #
            # Every Python scenario was unrunnable locally as a result. CI never
            # saw it: on Linux the extension resolves Python symbols dynamically
            # from the host interpreter rather than linking a framework, so the
            # mismatch is invisible there. This is the venv's own interpreter, not
            # a pinned version — it follows whatever Python the venv was created
            # with.
            "--interpreter", str(python_exe),
        ]
        if cargo_features:
            # Scope the wheel to a specific backend (e.g. sqlite-only lane).
            maturin_cmd += ["--no-default-features", "--features", cargo_features]

        print(f"[DEBUG] Running: {' '.join(maturin_cmd)} in {crate_dir}", flush=True)
        result = subprocess.run(
            maturin_cmd,
            cwd=str(crate_dir),
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode != 0:
            print(f"[DEBUG] Maturin STDERR: {result.stderr}", flush=True)
            print(f"[DEBUG] Maturin STDOUT: {result.stdout}", flush=True)
            raise subprocess.CalledProcessError(result.returncode, maturin_cmd)
    print("[DEBUG] Step 4 complete: wheel built", flush=True)

    # Find and install the wheel
    print("[DEBUG] Step 5: Finding and installing wheel...", flush=True)
    wheel_pattern = "cloaca-*.whl"
    # Maturin puts wheels in the workspace target, not the crate target
    wheel_dir = Path(prebuilt_dir) if use_prebuilt else REPO_ROOT / "target" / "wheels"
    wheel_files = list(wheel_dir.glob(wheel_pattern))

    if not wheel_files:
        raise FileNotFoundError(f"No wheel found matching {wheel_pattern} in {wheel_dir}")

    # Newest by mtime, not glob order: a backend-scoped run
    # (`--backend sqlite` builds `--no-default-features --features sqlite`)
    # can leave an older wheel here, and glob order is arbitrary.
    wheel_file = max(wheel_files, key=lambda p: p.stat().st_mtime)
    print(f"[DEBUG] Installing wheel: {wheel_file.name}", flush=True)
    # --force-reinstall is REQUIRED, not defensive: the version never changes
    # between builds, so plain `pip install` sees `cloaca 0.10.0` already
    # present and no-ops ("already satisfied") — silently keeping whatever
    # feature scope the previous run installed. The venv persists at the repo
    # root, so a `--backend sqlite` run followed by a postgres run left a
    # sqlite-only wheel in place and every postgres scenario died with
    # "postgres feature not enabled" while the harness reported a successful
    # build. CI never saw this: its runners are fresh and each backend is a
    # separate job, so the venv is always empty. --no-deps because the wheel's
    # deps are already installed above and we only want the wheel replaced.
    subprocess.run(
        [str(pip_exe), "install", "--force-reinstall", "--no-deps", str(wheel_file)],
        check=True,
        capture_output=True,
    )
    print("[DEBUG] Step 5 complete: wheel installed (forced)", flush=True)

    # Postcondition: prove the INSTALLED module has the backend the caller
    # asked for. Without this, a feature-scope mismatch surfaces much later as
    # a pile of scenario failures blaming the database URL ("Unable to detect
    # database backend ... postgres feature not enabled") while every build
    # step reported success. `DatabaseAdmin` is postgres-gated in the bindings,
    # so its presence is a reliable proxy for the postgres feature.
    wants_postgres = cargo_features is None or "postgres" in cargo_features
    probe = subprocess.run(
        [str(python_exe), "-c", "import cloaca; print(hasattr(cloaca, 'DatabaseAdmin'))"],
        capture_output=True,
        text=True,
        check=False,
    )
    if probe.returncode != 0:
        raise RuntimeError(
            f"installed cloaca wheel is not importable: {probe.stderr.strip()}"
        )
    has_postgres = probe.stdout.strip() == "True"
    if has_postgres != wants_postgres:
        raise RuntimeError(
            "installed cloaca wheel has the wrong feature scope: expected "
            f"postgres={wants_postgres}, got postgres={has_postgres}. The venv at "
            f"{venv.path} likely holds a wheel from a differently-scoped run — "
            "remove it and re-run."
        )
    print(
        f"[DEBUG] Step 5 verified: installed wheel has postgres={has_postgres}",
        flush=True,
    )

    return venv, python_exe, pip_exe
