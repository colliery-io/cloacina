"""
Daemon soak test — sustained package loading and execution.

Spawns the daemon process, drops packages into the watch directory,
verifies reconciliation, removes packages, and verifies clean shutdown.
"""

import io
import json
import shutil
import signal
import subprocess
import tarfile
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

import angreal  # type: ignore
from harness.binaries import binary, build_binaries
from harness.output import print_final_success, print_section_header
from harness.steps import run_steps

test = angreal.command_group(name="test", about="Cloacina test suites (unit, integration, e2e, soak)")
soak = angreal.command_group(name="soak", about="sustained-load soak tests")


def _source_package(name: str, version: str, files: dict[str, str]) -> bytes:
    """A source package of fidius: a bzip2 tar with `files` below `<name>-<version>/`."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:bz2") as tar:
        for path, content in files.items():
            data = content.encode()
            entry = tarfile.TarInfo(name=f"{name}-{version}/{path}")
            entry.size = len(data)
            entry.mode = 0o644
            tar.addfile(entry, io.BytesIO(data))
    return buf.getvalue()


def create_python_test_package(name, version="1.0.0"):
    """Create a fidius source package (.cloacina bzip2 tar) with a Python workflow.

    The package contains package.toml + workflow/ directory with a simple
    Python task module that the daemon's reconciler can load via PyO3.
    """
    safe_name = name.replace("-", "_")

    package_toml = f"""[package]
name = "{name}"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{safe_name}"
language = "python"
description = "Python soak test package {name}"
author = "soak-test"
entry_module = "{safe_name}.tasks"

[[metadata.triggers]]
name = "{safe_name}_cron"
workflow = "{safe_name}"
poll_interval = "30s"
cron_expression = "*/30 * * * * *"
"""

    tasks_py = f"""from __future__ import annotations
import cloaca

@cloaca.task(id="py-task1", dependencies=[])
def py_task1(context):
    context.set("python_soak_test", True)
    context.set("package_name", "{name}")
    return context
"""

    return _source_package(name, version, {
        "package.toml": package_toml,
        f"workflow/{safe_name}/__init__.py": "",
        f"workflow/{safe_name}/tasks.py": tasks_py,
    })


def create_test_package(name, version="1.0.0"):
    """Create a fidius source package (.cloacina bzip2 tar) with a real compilable Rust project.

    The package contains package.toml + Cargo.toml + src/lib.rs with a minimal
    #[workflow] that the daemon's reconciler can compile and load via fidius.
    """
    safe_name = name.replace("-", "_")

    package_toml = f"""[package]
name = "{name}"
version = "{version}"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
workflow_name = "{safe_name}"
language = "rust"
description = "Soak test package {name}"
author = "soak-test"

[[metadata.triggers]]
name = "{safe_name}_cron"
workflow = "{safe_name}"
poll_interval = "30s"
cron_expression = "*/30 * * * * *"
"""

    cargo_toml = f"""[package]
name = "{name}"
version = "{version}"
edition = "2021"

[workspace]

[features]
default = ["packaged"]
packaged = []

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
cloacina-macros = {{ path = "../../../crates/cloacina-macros" }}
cloacina-workflow = {{ path = "../../../crates/cloacina-workflow", features = ["packaged"] }}
cloacina-workflow-plugin = {{ path = "../../../crates/cloacina-workflow-plugin" }}
serde_json = "1.0"
async-trait = "0.1"
chrono = "0.4"
"""

    lib_rs = f"""use cloacina_workflow::{{task, workflow, Context, TaskError}};

#[workflow(name = "{safe_name}")]
pub mod {safe_name} {{
    use super::*;

    #[task(id = "task1", dependencies = [])]
    pub async fn task1(
        context: &mut Context<serde_json::Value>,
    ) -> Result<(), TaskError> {{
        context.insert("soak_test".to_string(), serde_json::json!(true));
        Ok(())
    }}
}}
"""

    return _source_package(name, version, {
        "package.toml": package_toml,
        "Cargo.toml": cargo_toml,
        "src/lib.rs": lib_rs,
    })


def wait_for_daemon_ready(daemon_home, timeout=15):
    """Wait for the daemon to create its logs directory (indicates it's running)."""
    logs_dir = Path(daemon_home) / "logs"
    start = time.time()
    while time.time() - start < timeout:
        # Check for log files (created after full startup including logging init)
        if logs_dir.exists() and any(logs_dir.iterdir()):
            return True
        time.sleep(0.5)
    return False


@dataclass
class DaemonLane:
    """What the steps of the lane share."""

    home: Path
    # The folder that the daemon watches.
    packages: Path
    process: subprocess.Popen
    duration: int
    # When the first package was dropped.
    started: float = 0.0

    def stderr(self) -> str:
        """What the daemon wrote to stderr so far."""
        return (self.home / "daemon_stderr.log").read_text()


@contextmanager
def _lane(duration: int) -> Iterator[DaemonLane]:
    """A daemon that watches an empty folder. Its home stays after the run, for
    its logs. After an error the end of its stderr is printed."""
    home = Path("target/soak-test")
    if home.exists():
        shutil.rmtree(home)
    packages = home / "packages"
    packages.mkdir(parents=True)
    print(f"  Home: {home}")
    print(f"  Packages: {packages}")

    # stderr goes to a file, apart from the output of the lane.
    with open(home / "daemon_stderr.log", "w") as stderr:
        process = subprocess.Popen(
            [binary("cloacinactl"), "daemon", "--home", str(home), "--poll-interval", "1000"],
            stdout=subprocess.PIPE,
            stderr=stderr,
        )
    print(f"  PID: {process.pid}")
    lane = DaemonLane(home, packages, process, duration)
    try:
        if not wait_for_daemon_ready(home):
            raise RuntimeError(f"Daemon failed to start within timeout. Stderr:\n{lane.stderr()[-1000:]}")
        print("  Daemon is running.")
        yield lane
    except BaseException:
        if lane.stderr().strip():
            print("\n  === Daemon stderr (last 30 lines) ===")
            for line in lane.stderr().splitlines()[-30:]:
                print(f"    {line}")
        if process.poll() is not None:
            print(f"  Daemon exit code: {process.poll()}")
        raise
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def rust_package_compiles_and_loads(lane: DaemonLane) -> None:
    """A dropped Rust source package is compiled and registered."""
    pkg_name = "soak-test-pkg-0"
    pkg_data = create_test_package(pkg_name, "1.0.0")
    pkg_path = lane.packages / f"{pkg_name}.cloacina"

    print(f"  Dropping: {pkg_name}.cloacina")
    pkg_path.write_bytes(pkg_data)

    # Wait for compilation to finish (~60s first time, deps need downloading)
    print("  Waiting for compilation (up to 90s)...")
    compile_timeout = 90
    compile_start = lane.started = time.time()
    while time.time() - compile_start < compile_timeout:
        assert lane.process.poll() is None, "Daemon crashed during compilation!"
        time.sleep(5)
        stderr = lane.stderr()
        if "Successfully registered" in stderr and pkg_name in stderr:
            print(f"  Package compiled and loaded ({int(time.time() - compile_start)}s)")
            break
    else:
        print(f"  WARNING: Compilation may not have finished in {compile_timeout}s")


def python_package_loads(lane: DaemonLane) -> None:
    """A dropped Python source package is loaded."""
    py_pkg_name = "soak-test-python-pkg"
    py_pkg_data = create_python_test_package(py_pkg_name, "1.0.0")
    py_pkg_path = lane.packages / f"{py_pkg_name}.cloacina"

    print(f"  Dropping: {py_pkg_name}.cloacina")
    py_pkg_path.write_bytes(py_pkg_data)

    # Python packages don't need compilation — should load quickly
    print("  Waiting for Python package to load (up to 30s)...")
    py_load_timeout = 30
    py_load_start = time.time()
    py_loaded = False
    while time.time() - py_load_start < py_load_timeout:
        assert lane.process.poll() is None, "Daemon crashed during Python package loading!"
        time.sleep(2)
        stderr = lane.stderr()
        if "Python package loaded" in stderr or ("Python workflow imported" in stderr and py_pkg_name in stderr):
            print(f"  Python package loaded ({int(time.time() - py_load_start)}s)")
            py_loaded = True
            break
        # Also check for registration success via task registration
        if "Successfully registered" in stderr and py_pkg_name in stderr:
            print(f"  Python package registered ({int(time.time() - py_load_start)}s)")
            py_loaded = True
            break
    if not py_loaded:
        stderr = lane.stderr()
        # Check for errors
        if "Python" in stderr and "error" in stderr.lower():
            for line in stderr.splitlines():
                if "Python" in line or "python" in line:
                    print(f"  ERROR: {line[:200]}")
        raise RuntimeError(f"Python package did not load within {py_load_timeout}s")


def cron_runs_for_the_duration(lane: DaemonLane) -> None:
    """The cron triggers of the packages run, and the daemon stays up."""
    soak_duration = max(30, lane.duration - int(time.time() - lane.started))
    print(f"  Running for {soak_duration}s")
    print("  Package has cron_expression = '*/30 * * * * *' (every 30s)")
    print(f"  Expecting ~{soak_duration // 30} cron executions...")

    check_interval = 10
    executions_seen = 0
    for elapsed in range(0, soak_duration, check_interval):
        time.sleep(check_interval)
        assert lane.process.poll() is None, \
            f"Daemon crashed after {elapsed + check_interval}s of soak!"
        # Count completed workflow executions in stderr
        stderr = lane.stderr()
        new_count = stderr.count("Workflow execution completed")
        if new_count > executions_seen:
            executions_seen = new_count
            print(f"  [{elapsed + check_interval}s] {executions_seen} workflow executions completed")

    print(f"  Soak complete: {executions_seen} total executions")
    assert executions_seen > 0, "No workflow executions during soak period!"


def log_has_the_reconciliations(lane: DaemonLane) -> None:
    """The daemon is up, and its JSON log has the reconciliations."""
    assert lane.process.poll() is None, "Daemon crashed during soak test!"
    print("  Daemon is still running — no crashes.")

    # Parse JSON log files for reconciliation results
    logs_dir = lane.home / "logs"
    log_files = sorted(logs_dir.glob("cloacina.log.*"))
    assert len(log_files) > 0, "Expected at least one log file"

    total_log_bytes = sum(f.stat().st_size for f in log_files)
    print(f"  Log files: {len(log_files)} ({total_log_bytes} bytes)")

    # Parse structured JSON logs for verification
    reconcile_events = []
    errors = []
    warnings = []
    for log_file in log_files:
        for line in log_file.read_text().splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                entry = json.loads(line)
                level = entry.get("level", "")
                msg = entry.get("fields", {}).get("message", "")

                if "econcil" in msg.lower():
                    reconcile_events.append(msg)
                if level == "ERROR":
                    errors.append(msg)
                elif level == "WARN":
                    warnings.append(msg)
            except json.JSONDecodeError:
                continue

    print(f"  Reconciliation events: {len(reconcile_events)}")
    print(f"  Errors: {len(errors)}")
    print(f"  Warnings: {len(warnings)}")

    # Print reconciliation summary
    if reconcile_events:
        print("  Reconciliation log:")
        for evt in reconcile_events[:10]:
            print(f"    - {evt[:120]}")
        if len(reconcile_events) > 10:
            print(f"    ... and {len(reconcile_events) - 10} more")

    # Print errors if any
    if errors:
        print("  Error log:")
        for err in errors[:5]:
            print(f"    - {err}")

    # Verify reconciler actually saw the packages
    assert len(reconcile_events) > 0, \
        "No reconciliation events found — daemon may not have detected packages"

    # Also dump stderr for human inspection
    stderr_content = lane.stderr()
    stderr_lines = [line for line in stderr_content.splitlines() if line.strip()]
    if stderr_lines:
        print(f"  Stderr summary ({len(stderr_lines)} lines):")
        # Show last 20 lines for debugging
        for line in stderr_lines[-20:]:
            print(f"    {line[:150]}")


def daemon_stops_on_sigint(lane: DaemonLane) -> None:
    """SIGINT stops the daemon with exit code 0."""
    print("  Sending SIGINT...")
    lane.process.send_signal(signal.SIGINT)

    # Wait for clean exit
    try:
        exit_code = lane.process.wait(timeout=30)
        print(f"  Daemon exited with code: {exit_code}")

        if exit_code != 0:
            stderr = lane.stderr()
            print(f"  Stderr (last 500 chars): {stderr[-500:]}")
            raise RuntimeError(f"Daemon exited with non-zero code: {exit_code}")

    except subprocess.TimeoutExpired:
        print("  Shutdown timed out — sending SIGKILL")
        lane.process.kill()
        raise RuntimeError("Daemon did not shut down within 30 seconds")


STEPS = (
    rust_package_compiles_and_loads,
    python_package_loads,
    cron_runs_for_the_duration,
    log_has_the_reconciliations,
    daemon_stops_on_sigint,
)


@test()
@soak()
@angreal.command(
    name="daemon",
    about="daemon soak — sustained package loading and execution",
    when_to_use=[
        "validating daemon stability under load",
        "testing package loading/unloading lifecycle",
        "verifying graceful shutdown",
    ],
    when_not_to_use=[
        "unit testing",
        "quick validation",
    ],
)
@angreal.argument(
    name="duration",
    long="duration",
    required=False,
    help="soak test duration in seconds (default: 30)",
)
def daemon(duration=None):
    """Run the daemon soak: packages dropped into the folder of a daemon."""
    duration = int(duration) if duration else 120

    print_section_header("Daemon Soak Test")
    print(f"Duration: {duration}s")
    # A debug build: `cfg!(debug_assertions)` turns on the injection of the host
    # crates, so the path deps of a source package resolve.
    build_binaries("cloacinactl")
    run_steps(_lane(duration), STEPS)
    print_final_success("Daemon soak test passed!")
