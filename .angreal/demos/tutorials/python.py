"""demos tutorials python — run individual Python tutorial examples."""

import contextlib
import os
import shutil
import subprocess
import sys

import angreal  # type: ignore
from harness import tutorial_pages
from harness.paths import REPO_ROOT
from harness.postgres import run_database
from harness.wheel import install_cloaca

from .._utils import get_python_tutorial_files

demos = angreal.command_group(name="demos", about="run Cloacina demonstration projects")
tutorials = angreal.command_group(name="tutorials", about="run tutorial examples")
python_group = angreal.command_group(name="python", about="Python tutorial examples")


def _run_python_tutorial(tutorial_num, tutorial_rel_path, backend="sqlite", python_exe=None):
    """Run one Python tutorial.

    Standalone form (``python_exe`` is None): builds a fresh cloaca wheel +
    venv, and removes the venv afterwards. Shared form (``python_exe`` given —
    the `all` command): the caller owns the wheel and the venv. With postgres,
    each run has a database of its own, so no tutorial and no retry sees the
    state of a different one.
    """
    # All prints flush=True so CI logs land in order — buffered stdout
    # has burned us before (tutorial would exit silently between Step 5
    # and "Executing tutorial N..." with no diagnostic).
    tutorial_path = REPO_ROOT / tutorial_rel_path

    if not tutorial_path.exists():
        print(f"ERROR: Tutorial file not found: {tutorial_path}", flush=True)
        return 1

    owns_env = python_exe is None
    venv_name = f"tutorial-{tutorial_num}-unified"
    venv_path = REPO_ROOT / venv_name

    try:
        if owns_env:
            print("Building cloaca wheel and tutorial venv...", flush=True)
            _venv, python_exe, _pip_exe = install_cloaca(venv_name)

        print(f"[diagnostic] post-venv: tutorial_num={tutorial_num} backend={backend} "
              f"venv={venv_path} python={python_exe}", flush=True)

        if backend == "sqlite":
            for db_file in REPO_ROOT.glob(f"python_tutorial_{tutorial_num}.db*"):
                try:
                    db_file.unlink()
                except FileNotFoundError:
                    pass

        with contextlib.ExitStack() as stack:
            env = os.environ.copy()
            if backend == "postgres":
                # The tutorials' own fallback URL is the user-facing port 5432.
                database = stack.enter_context(run_database(f"tutorial-{tutorial_num}"))
                env["DATABASE_URL"] = database.url
            result = _execute(tutorial_num, tutorial_path, python_exe, env)

        if result.returncode == 0:
            print(f"SUCCESS: Tutorial {tutorial_num} completed.", flush=True)
            print(result.stdout, flush=True)
            return 0
        print(f"FAILED: Tutorial {tutorial_num} failed (exit {result.returncode}).", flush=True)
        print("--- tutorial stderr ---", flush=True)
        print(result.stderr or "(empty)", flush=True)
        print("--- tutorial stdout ---", flush=True)
        print(result.stdout or "(empty)", flush=True)
        print("--- end tutorial output ---", flush=True)
        return 1

    except subprocess.TimeoutExpired as e:
        print(f"TIMEOUT: Tutorial {tutorial_num} timed out after 5 minutes", flush=True)
        if e.stdout:
            print("--- partial stdout ---", flush=True)
            print(e.stdout.decode("utf-8", errors="replace") if isinstance(e.stdout, bytes) else e.stdout, flush=True)
        if e.stderr:
            print("--- partial stderr ---", flush=True)
            print(e.stderr.decode("utf-8", errors="replace") if isinstance(e.stderr, bytes) else e.stderr, flush=True)
        return 1
    except Exception as e:
        # Print BOTH the exception summary AND the full traceback so CI
        # never has to guess what failed.
        import traceback as _tb
        print(f"ERROR: Tutorial {tutorial_num} setup failed: {type(e).__name__}: {e}", flush=True)
        print("--- traceback ---", flush=True)
        _tb.print_exc()
        sys.stdout.flush()
        sys.stderr.flush()
        return 1
    finally:
        if owns_env and venv_path.exists():
            shutil.rmtree(venv_path)


def _execute(tutorial_num, tutorial_path, python_exe, env):
    """Run the tutorial file. Returns the ended process."""
    print(f"Executing tutorial {tutorial_num}...", flush=True)
    # `python -u` forces unbuffered stdio in the child so CI sees
    # progress + tracebacks even if the tutorial crashes mid-stream.
    return subprocess.run(
        [str(python_exe), "-u", str(tutorial_path)],
        cwd=str(tutorial_path.parent),
        capture_output=True,
        text=True,
        timeout=300,
        env=env,
        check=False,
    )


def _resolve_backend(number, backend):
    """The per-tutorial backend rule: 06 (multi-tenancy) is postgres-only."""
    if number == "06" and backend == "sqlite":
        return "postgres"
    return backend


def _register(tutorial_file, tutorial_rel_path):
    parts = tutorial_file.replace(".py", "").split("_")
    if parts[0].isdigit():
        number = parts[0]
    else:
        number = "??"
    leaf = number

    @demos()
    @tutorials()
    @python_group()
    @angreal.command(
        name=leaf,
        about=f"run Python Tutorial {number}",
        when_to_use=["learning Cloacina's Python surface", "validating a tutorial change"],
        when_not_to_use=["production deployment", "performance benchmarking"],
        tool=angreal.ToolDescription(
            f"Run Python Tutorial {number}. With `--backend postgres`, it starts "
            "the dev Postgres when needed, makes a database for the run and drops it at the "
            "end. It removes no volume and leaves the services running.",
            risk_level="safe",
        ),
    )
    @angreal.argument(
        name="backend",
        long="backend",
        help="Database backend (postgres/sqlite, default: sqlite)",
        required=False,
    )
    def _cmd(backend=None):
        backend = backend or "sqlite"
        if backend not in ("postgres", "sqlite"):
            print(f"Error: invalid backend '{backend}' (use 'postgres' or 'sqlite').")
            return 1
        if _resolve_backend(number, backend) != backend:
            print("Tutorial 06 (multi-tenancy) requires PostgreSQL; switching backend.")
            backend = "postgres"
        return _run_python_tutorial(number, tutorial_rel_path, backend)

    _cmd.__name__ = f"python_tutorial_{number}"
    return _cmd


_commands = {
    fname: _register(fname, path) for fname, path in get_python_tutorial_files()
}


# --- `demos tutorials python pages` — the code on the pages -------------------
#
# CLOACINA-T-1620: runs the Python code of each embed tutorial page. The files
# in `examples/tutorials/python/` are different programs. CLOACINA-T-1606: also
# runs the Python projects of the pages in `PROJECT_PAGES`. `demos tutorials
# rust pages` does the two for Rust.

def _run_pages(python_exe):
    """Run the Python code of the pages. Returns `(label, passed)` of each page."""
    results = []
    for name, path in tutorial_pages.python_pages(REPO_ROOT):
        label = f"Python page {name}"
        print(f"\n=== {label} ===", flush=True)
        rc = tutorial_pages.check_python_page(REPO_ROOT, name, path, python_exe)
        results.append((label, rc == 0))
    for name, rel_path in tutorial_pages.PROJECT_PAGES.items():
        label = f"Python page {name}"
        print(f"\n=== {label} ===", flush=True)
        rc = tutorial_pages.check_projects(REPO_ROOT, name, REPO_ROOT / rel_path, python_exe)
        results.append((label, rc == 0))
    return results


@demos()
@tutorials()
@python_group()
@angreal.command(
    name="pages",
    about="run the Python code of the tutorial pages and the tests of the testing how-to",
    when_to_use=["after a change of a tutorial page or the testing how-to", "after a change of the Python bindings"],
    when_not_to_use=["running the tutorial files (use `all` or a numbered command)"],
)
def run_pages():
    """Build the cloaca wheel, and run the Python code of the pages with it."""
    venv_name = "tutorial-pages-unified"
    try:
        _venv, python_exe, _pip_exe = install_cloaca(venv_name)
        results = _run_pages(python_exe)
    finally:
        shutil.rmtree(REPO_ROOT / venv_name, ignore_errors=True)
    failed = [label for label, ok in results if not ok]
    if failed:
        print(f"\n{len(failed)} page(s) failed: {', '.join(failed)}", flush=True)
        return 1
    return 0


# --- `demos tutorials python all` — every tutorial, one wheel -----------------
#
# CI used to run a 21-leg matrix (11 tutorials x 2 backends), and every leg
# rebuilt the cloaca wheel from scratch in release mode (~7 min) to run a
# tutorial that takes seconds. This builds the wheel ONCE and runs every
# tutorial against it for each requested backend, each postgres run on a
# database of its own.

# Tutorial 05 (cron scheduling) hardcodes postgres; it has no sqlite form.
_POSTGRES_ONLY = {"05"}


@demos()
@tutorials()
@python_group()
@angreal.command(
    name="all",
    about="run every Python tutorial and the Python code of the pages against one shared cloaca wheel (the CI lane form)",
    when_to_use=["CI tutorial gate", "validating all tutorials after a bindings change"],
    when_not_to_use=["iterating on a single tutorial (use its numbered command)"],
    tool=angreal.ToolDescription(
        "Runs all Python tutorials. When postgres is in scope, it starts the dev "
        "Postgres when needed, makes a database for each run and drops it at the end. "
        "It removes no volume and leaves the services running.",
        risk_level="safe",
    ),
)
@angreal.argument(
    name="backend",
    long="backend",
    required=False,
    help="postgres, sqlite, or both (default: both)",
)
@angreal.argument(
    name="attempts",
    long="attempts",
    required=False,
    help="attempts per tutorial before it counts as failed (default 1)",
)
def run_all(backend=None, attempts=None):
    backend = backend or "both"
    if backend not in ("postgres", "sqlite", "both"):
        print(f"Error: invalid backend '{backend}' (use 'postgres', 'sqlite' or 'both').")
        return 1
    backends = ["sqlite", "postgres"] if backend == "both" else [backend]
    max_attempts = max(1, int(attempts or 1))

    entries = []
    for fname, rel_path in sorted(get_python_tutorial_files()):
        number = fname.split("_", 1)[0]
        if number.isdigit():
            entries.append((number, rel_path))
    if not entries:
        print("No Python tutorials discovered.")
        return 1

    # (number, path, effective backend) — the sqlite pass skips postgres-only
    # tutorials and routes 06 to postgres, mirroring the standalone commands.
    # Deduped on (number, effective backend): 06's sqlite→postgres rerouting
    # used to schedule it twice on postgres.
    plan = []
    seen = set()
    for b in backends:
        for number, rel_path in entries:
            if b == "sqlite" and number in _POSTGRES_ONLY:
                continue
            eff = _resolve_backend(number, b)
            if (number, eff) in seen:
                continue
            seen.add((number, eff))
            plan.append((number, rel_path, eff))

    venv_name = "tutorial-all-unified"
    venv_path = REPO_ROOT / venv_name
    results = []
    try:
        print("Building cloaca wheel and shared tutorial venv (once)...", flush=True)
        _venv, python_exe, _pip_exe = install_cloaca(venv_name)

        for number, rel_path, b in plan:
            label = f"Python Tutorial {number} ({b})"
            rc = 1
            for attempt in range(1, max_attempts + 1):
                print(f"\n=== {label} (attempt {attempt}/{max_attempts}) ===", flush=True)
                rc = _run_python_tutorial(number, rel_path, b, python_exe=python_exe)
                if rc == 0:
                    break
            results.append((label, rc == 0))
        results.extend(_run_pages(python_exe))
    except Exception as e:
        import traceback as _tb
        print(f"ERROR: shared tutorial setup failed: {type(e).__name__}: {e}", flush=True)
        _tb.print_exc()
        sys.stdout.flush()
        return 1
    finally:
        if venv_path.exists():
            shutil.rmtree(venv_path, ignore_errors=True)

    print("\n=== Python tutorial summary ===", flush=True)
    for label, ok in results:
        print(f"  {'ok  ' if ok else 'FAIL'} {label}", flush=True)
    failed = [label for label, ok in results if not ok]
    if failed:
        print(f"\n{len(failed)} tutorial run(s) failed: {', '.join(failed)}", flush=True)
        return 1
    print(f"\nAll {len(results)} Python tutorial runs passed.", flush=True)
    return 0
