import contextlib
import os
import shutil
import subprocess
import sys
from pathlib import Path

import angreal  # type: ignore
from harness.postgres import RunDatabase, run_database

from ._python_utils import (
    TestAggregator,
    _build_and_install_cloaca_unified,
    run_pytest_scenarios,
)
from ._utils import print_final_success, print_section_header


def _local_crate_patch_block() -> str:
    """A `[patch.crates-io]` block mapping every workspace crate to its local
    path — the file-based dependency resolution the compiler's `--dev-workspace`
    injects at build time (CLOACINA-T-0887). Ship-form example packages declare
    their cloacina deps as crates.io VERSION deps (`= "0.10"`), which are
    unpublished; a plain `cargo build` of such an example can't resolve them
    against crates.io, so we point them at the local checkout for testing."""
    repo = Path(__file__).resolve().parents[2]
    lines = ["", "[patch.crates-io]"]
    for cargo_toml in sorted((repo / "crates").glob("*/Cargo.toml")):
        name = None
        in_pkg = False
        for raw in cargo_toml.read_text().splitlines():
            s = raw.strip()
            if s == "[package]":
                in_pkg = True
                continue
            if s.startswith("[") and s != "[package]":
                in_pkg = False
            if in_pkg and s.startswith("name") and "=" in s:
                name = s.split("=", 1)[1].strip().strip('"')
                break
        if name:
            lines.append(f'{name} = {{ path = "{cargo_toml.parent}" }}')
    return "\n".join(lines) + "\n"


def _build_shipform_fixture(example_rel: str, pkg: str):
    """Build a ship-form (version-dep) example package as a test fixture with
    file-based dependency resolution. Ship-form examples carry crates.io VERSION
    deps and rely on the compiler's `--dev-workspace` to patch them to local
    paths on the gold path; a plain `cargo build` has no such patch, so we append
    the local `[patch.crates-io]` block to a temporary copy of the example's
    Cargo.toml (and its Cargo.lock is already local-shaped), then restore both so
    the shipped example stays pristine. Path-dep examples (already file-based)
    build as-is."""
    repo = Path(__file__).resolve().parents[2]
    example_dir = repo / example_rel
    cargo_toml = example_dir / "Cargo.toml"
    cargo_lock = example_dir / "Cargo.lock"
    original_toml = cargo_toml.read_text()
    original_lock = cargo_lock.read_text() if cargo_lock.exists() else None
    # Detect a REAL patch section (a section header line), not the substring in a
    # doc comment — several examples mention `[patch.crates-io]` in comments.
    already_patched = any(
        line.strip() == "[patch.crates-io]" for line in original_toml.splitlines()
    )
    if already_patched:
        subprocess.run(["cargo", "build", "-p", pkg], check=True, cwd=str(example_dir))
        return
    try:
        cargo_toml.write_text(original_toml + _local_crate_patch_block())
        subprocess.run(["cargo", "build", "-p", pkg], check=True, cwd=str(example_dir))
    finally:
        cargo_toml.write_text(original_toml)
        if original_lock is not None:
            cargo_lock.write_text(original_lock)


def _build_template_fixture(fixture: str) -> None:
    """Build `examples/fixtures/<fixture>` from a copy under
    `target/test-packages/staged`, with `__WORKSPACE__` in its Cargo.toml
    set to this checkout. The copy keeps its `target` folder between runs."""
    src = os.path.join("examples", "fixtures", fixture)
    dst = os.path.join("target", "test-packages", "staged", fixture)
    shutil.copytree(src, dst, dirs_exist_ok=True, ignore=shutil.ignore_patterns("target"))
    cargo_toml = os.path.join(dst, "Cargo.toml")
    with open(cargo_toml) as f:
        text = f.read()
    with open(cargo_toml, "w") as f:
        f.write(text.replace("__WORKSPACE__", os.getcwd()))
    subprocess.run(["cargo", "build", "-p", fixture], check=True, cwd=dst)


def build_test_packages(backend=None):
    """Pre-build test packages before running integration tests.

    This builds the example workflow packages separately from the test binary,
    avoiding the fork-after-OpenSSL-init issue on Linux that causes SIGSEGV.
    The packages are stored in target/test-packages/ and loaded at test runtime.

    Note: Example packages are backend-agnostic (they only use cloacina-macros
    and cloacina-workflow), so we don't pass backend features to them.
    """
    print_section_header("Pre-building test packages")

    # Create output directory
    os.makedirs("target/test-packages", exist_ok=True)

    # Build packaged-workflow-example (debug mode to match test binary wire
    # format). Ship-form (version-dep) example → build with local crate patch.
    print("Building packaged-workflow-example...")
    _build_shipform_fixture(
        "examples/features/workflows/packaged-workflows", "packaged-workflow-example"
    )

    # Build simple-packaged-demo (debug mode to match test binary wire format).
    print("Building simple-packaged-demo...")
    _build_shipform_fixture(
        "examples/features/workflows/simple-packaged", "simple-packaged-demo"
    )

    # CLOACINA-T-0550 / COLLIERY-I-0101 T-D — primitive-only fixtures exercised by
    # primitive_only_packaging.rs integration tests.
    for fixture in (
        "reactor-only-rust",
        "reactor-subscriber-rust",
        "trigger-only-rust",
        "mixed-rust",
    ):
        print(f"Building {fixture}...")
        subprocess.run(
            ["cargo", "build", "-p", fixture],
            check=True,
            cwd=f"examples/fixtures/{fixture}",
        )

    # CLOACINA-T-1378: a fixture whose Cargo.toml has `__WORKSPACE__` paths
    # (the form the e2e lanes publish) is built from a copy with the paths
    # of this checkout. packaged_polling_accumulator.rs loads the library.
    for fixture in ("tenant-code-polling-rust",):
        print(f"Building {fixture}...")
        _build_template_fixture(fixture)

    print("Test packages built successfully.")

test = angreal.command_group(name="test", about="Cloacina test suites (unit, integration, e2e, soak)")


@test()
@angreal.command(
    name="integration",
    about="run integration tests with backing services (Rust + Python pytest scenarios)",
    when_to_use=["testing with real databases", "validating service integrations", "end-to-end testing"],
    when_not_to_use=["unit testing", "quick validation", "environments without Docker"]
)
@angreal.argument(
    name="filter",
    required=False,
    help="filter tests by name pattern (cargo test substring + pytest -k)"
)
@angreal.argument(
    name="skip_docker",
    long="skip-docker",
    help="skip Docker setup/teardown for manual service management",
    takes_value=False,
    is_flag=True
)
@angreal.argument(
    name="backend",
    long="backend",
    required=False,
    help="run tests for specific backend: 'postgres', 'sqlite', or both if not specified"
)
@angreal.argument(
    name="features",
    long="features",
    required=False,
    help="cargo features to use (default: 'postgres,sqlite,macros')"
)
@angreal.argument(
    name="skip_python",
    long="skip-python",
    help="skip Python pytest scenarios (run only Rust integration tests)",
    takes_value=False,
    is_flag=True,
)
@angreal.argument(
    name="python_file",
    long="python-file",
    required=False,
    help="run a single tests/python/<name>.py scenario file (still scoped per-backend)",
)
@angreal.argument(
    name="skip_rust",
    long="skip-rust",
    help="skip the Rust cargo test layer (run only the Python pytest scenarios)",
    takes_value=False,
    is_flag=True,
)
def integration(
    filter=None,
    skip_docker=False,
    backend=None,
    features=None,
    skip_python=False,
    python_file=None,
    skip_rust=False,
):
    """Run integration tests against PostgreSQL and/or SQLite databases.

    Two layers run per backend:
      1. Rust integration tests (cargo test -p cloacina --test integration ...).
      2. Python pytest scenarios under tests/python/ against a freshly built
         cloaca wheel — these exercise the Python binding surface end-to-end.
    Use --skip-python to run only the Rust layer, --skip-rust to run only the
    Python layer (CI runs the two layers as parallel jobs — they share nothing
    but the database, and serializing them doubled the lane's critical path).

    Tests are compiled once with both backends enabled. By default, PostgreSQL
    tests run first, then SQLite tests run separately to avoid cross-backend
    interference. Use --backend to run only one backend's tests.
    """

    run_postgres = backend is None or backend == "postgres"
    run_sqlite = backend is None or backend == "sqlite"
    backends_to_run = [b for b, on in (("postgres", run_postgres), ("sqlite", run_sqlite)) if on]

    cargo_features = features if features else "postgres,sqlite,macros"
    # When a single backend is explicitly requested (and --features wasn't
    # overridden), compile for THAT backend only. `get_or_init_fixture()` is
    # `#[cfg(feature = "postgres")]` → it resolves to Postgres whenever the
    # postgres feature is compiled in, so a both-features build run under
    # `--backend sqlite` makes default-fixture tests (e.g. scheduler::trigger_rules)
    # reach for Postgres — which the sqlite lane doesn't start. A name `filter`
    # that matches those tests then fails spuriously. Single-backend builds keep
    # the fixture aligned with the lane and make filters robust. The default
    # (no --backend) still compiles once with both backends.
    if features is None and backend == "sqlite":
        cargo_features = "sqlite,macros"
    elif features is None and backend == "postgres":
        cargo_features = "postgres,macros"
    is_default_features = cargo_features == "postgres,sqlite,macros"

    if skip_rust and skip_python:
        raise RuntimeError("--skip-rust and --skip-python together leave nothing to run")

    # The pre-built example packages are loaded only by the Rust integration
    # tests (tests/python has no packaged-workflow consumer), so a python-only
    # run skips the six fixture builds entirely.
    if not skip_rust:
        if is_default_features:
            build_test_packages()
        else:
            build_test_packages(backend=backend)

    project_root = Path(angreal.get_root()).parent
    venv_name = "test-env-unified"
    venv_path = project_root / venv_name
    py_venv = None
    py_aggregator = TestAggregator()

    if not skip_python:
        try:
            print_section_header("Building unified cloaca wheel for Python scenarios")
            # Pass the cargo feature set through so the wheel matches the
            # lane. Otherwise a sqlite-only lane builds the wheel with
            # maturin's defaults (postgres+sqlite+macros) and the resulting
            # libcloacina.so fails to link when libpq has been removed from
            # the runner to verify sqlite-only purity.
            py_venv, _python_exe, _pip_exe = _build_and_install_cloaca_unified(
                venv_name, cargo_features=cargo_features if not is_default_features else None,
            )
        except Exception as e:
            print(f"Failed to build cloaca wheel for Python scenarios: {e}", file=sys.stderr)
            if venv_path.exists():
                shutil.rmtree(venv_path, ignore_errors=True)
            raise

    if run_postgres:
        print_section_header("Making the database of this run")
        # `--skip-docker`: the caller runs Postgres. The run still has its own
        # database there.
        run = run_database("integration", services=(), start=not skip_docker)
    else:
        run = contextlib.nullcontext()

    with run as database:
        _run_backends(
            backends_to_run, cargo_features, is_default_features, filter, python_file,
            skip_rust, py_venv, py_aggregator, database,
        )

    # COLLIERY-I-0139: clean the venv ONLY on success. On failure it must
    # survive — CI's core-dump analysis step needs the (unstripped) cloaca .so
    # inside it to symbolize backtraces.
    if py_venv is not None and venv_path.exists():
        print(f"\nCleaning up Python test environment: {venv_name}")
        shutil.rmtree(venv_path, ignore_errors=True)


def _run_backends(
    backends, cargo_features, is_default_features, filter, python_file,
    skip_rust, py_venv, py_aggregator, database: RunDatabase | None,
):
    """Run the Rust layer and the Python layer of each backend. `py_venv`:
    None skips the Python layer. `database`: the Postgres database of the run,
    None when no backend needs one."""
    test_env = os.environ.copy()
    if database is not None:
        test_env["CLOACINA_TEST_DATABASE_URL"] = database.url
        # The server's lib tests read this one when they compile, so each run
        # compiles that test binary again.
        test_env["CLOACINA_SERVER_TEST_DATABASE_URL"] = database.url
    python_failures = 0
    try:
        # Build feature flags - use --no-default-features for non-default feature sets
        feature_args = ["--features", cargo_features]
        if not is_default_features:
            feature_args = ["--no-default-features"] + feature_args

        for backend_name in backends:
            if skip_rust:
                print_section_header(
                    f"Skipping {backend_name.title()} Rust integration tests (--skip-rust)"
                )
            else:
                print_section_header(f"Running {backend_name.title()} Rust integration tests")
                cargo_cmd = ["cargo", "test", "-p", "cloacina", "--test", "integration"] + feature_args
                if backend_name == "postgres":
                    cargo_cmd += ["--", "--test-threads=1", "--nocapture", "--skip", "sqlite"]
                else:
                    cargo_cmd += ["--", "--test-threads=1", "--nocapture", "sqlite"]
                if filter:
                    cargo_cmd.append(filter)
                subprocess.run(cargo_cmd, check=True, env=test_env)

            # cloacina-server lib tests (CLOACINA-T-0636). These are DB-backed
            # router/handler/metrics tests living in cloacina-server's lib
            # target; they need Postgres (the server is Postgres-only) so they
            # run only in the postgres lane. Previously orphaned — no suite ran
            # them, so they drifted.
            if backend_name == "postgres" and not skip_rust:
                print_section_header("Running cloacina-server lib tests (Postgres)")
                server_cmd = ["cargo", "test", "-p", "cloacina-server", "--lib"]
                if filter:
                    server_cmd.append(filter)
                server_cmd += ["--", "--test-threads=1"]
                subprocess.run(server_cmd, check=True, env=test_env)

            if py_venv is not None:
                print_section_header(f"Running {backend_name.title()} Python pytest scenarios")
                ok = run_pytest_scenarios(
                    venv=py_venv,
                    project_root=Path(angreal.get_root()).parent,
                    backend_name=backend_name,
                    aggregator=py_aggregator,
                    filter=filter,
                    file=python_file,
                    database=database if backend_name == "postgres" else None,
                )
                if not ok:
                    python_failures += 1

        if python_failures:
            py_aggregator.print_failure_report()
            failed = len(py_aggregator.get_failed_results())
            raise RuntimeError(f"{failed} Python pytest scenario file(s) failed")

        print_final_success("All integration tests passed!")
    except subprocess.CalledProcessError as e:
        print(f"Integration tests failed with error: {e}", file=sys.stderr)
        raise RuntimeError(f"Integration tests failed with return code {e.returncode}")
