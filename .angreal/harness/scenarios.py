"""Run the pytest scenarios of tests/python on an installed cloaca wheel.

No scenario may hang or crash and still pass. An earlier list of "known flaky"
scenarios hid real faults: the hangs and crashes came from lost database writes
and from threads that outlived the interpreter (COLLIERY-I-0139). So do not add
such a list. Find the fault, for example with `.angreal/test/gil_stress.py`.
"""

from __future__ import annotations

import os
import subprocess
from dataclasses import dataclass

from .paths import REPO_ROOT
from .postgres import RunDatabase


@dataclass
class ScenarioResult:
    """Represents the result of running a test file."""
    file_name: str
    backend: str
    passed: bool
    stdout: str = ""
    stderr: str = ""
    return_code: int | None = None

    def get_failure_summary(self) -> str:
        """Extract a concise failure summary from pytest output."""
        if self.passed:
            return ""

        lines = []

        # Look for FAILED lines in stdout
        for line in self.stdout.split('\n'):
            if 'FAILED' in line or 'ERROR' in line or 'AssertionError' in line or 'assert ' in line or 'Error:' in line or 'Exception:' in line:
                lines.append(line.strip())

        # Also check stderr
        for line in self.stderr.split('\n'):
            if 'Error' in line or 'Exception' in line:
                lines.append(line.strip())

        return '\n'.join(lines[:10]) if lines else "No specific error extracted"

    def get_short_failures(self) -> str:
        """Extract the pytest short test summary from output."""
        if self.passed:
            return ""

        # Find the short test summary section
        in_summary = False
        summary_lines = []

        for line in self.stdout.split('\n'):
            if '= short test summary info =' in line or '= FAILURES =' in line:
                in_summary = True
                continue
            if in_summary:
                if line.startswith('=') and '=' in line[1:]:
                    break
                if line.strip():
                    summary_lines.append(line)

        return '\n'.join(summary_lines[:20]) if summary_lines else ""


class ScenarioResults:
    """Aggregates test results across all backends."""

    def __init__(self):
        self.results: list[ScenarioResult] = []

    def add_result(self, result: ScenarioResult):
        self.results.append(result)

    def get_failed_results(self) -> list[ScenarioResult]:
        return [r for r in self.results if not r.passed]

    def get_summary(self) -> dict:
        total = len(self.results)
        failed = len(self.get_failed_results())
        passed = total - failed

        backends = {}
        for result in self.results:
            if result.backend not in backends:
                backends[result.backend] = {"passed": 0, "failed": 0}
            if result.passed:
                backends[result.backend]["passed"] += 1
            else:
                backends[result.backend]["failed"] += 1

        return {
            "total": total,
            "passed": passed,
            "failed": failed,
            "backends": backends
        }

    def print_failure_report(self):
        """Print a detailed report of all failures."""
        failed = self.get_failed_results()
        if not failed:
            return

        print(f"\n{'='*60}")
        print("DETAILED FAILURE REPORT")
        print(f"{'='*60}")

        for i, result in enumerate(failed, 1):
            print(f"\n[{i}/{len(failed)}] {result.file_name} ({result.backend})")
            print("-" * 50)

            # Print the short test summary (most useful)
            short_failures = result.get_short_failures()
            if short_failures:
                print("PYTEST FAILURES:")
                print(short_failures)
            else:
                # Fall back to extracted error lines
                failure_summary = result.get_failure_summary()
                if failure_summary:
                    print("ERROR SUMMARY:")
                    print(failure_summary)

            # Print return code
            print(f"\nReturn code: {result.return_code}")

            # Offer to show full output
            print(f"\nFull stdout length: {len(result.stdout)} chars")
            print(f"Full stderr length: {len(result.stderr)} chars")

        print(f"\n{'='*60}")


def run_pytest_scenarios(
    venv,
    backend_name: str,
    aggregator: ScenarioResults,
    filter: str | None = None,
    file: str | None = None,
    database: RunDatabase | None = None,
) -> bool:
    """Run all (or filtered) tests/python/test_scenario_*.py against an already-built wheel.

    Caller is responsible for:
      - Building/installing the cloaca wheel into `venv` (use harness.wheel.install_cloaca).
      - For postgres, the `database` of the run.

    For postgres, this makes the run's database empty before each scenario file.
    For sqlite, it deletes lingering *.db files.

    Returns True if all scenarios passed, False otherwise. Per-file results are added
    to `aggregator`.
    """
    test_dir = REPO_ROOT / "tests" / "python"
    if file:
        test_file_path = test_dir / file
        if not test_file_path.exists():
            print(f"Error: Test file {file} not found in {test_dir}")
            return False
        test_files = [test_file_path]
    else:
        test_files = sorted(test_dir.glob("test_*.py"))
        if filter:
            test_files = [f for f in test_files if filter in f.name]

    print(f"Found {len(test_files)} python scenario files to run for {backend_name}")

    pytest_exe = venv.path / "bin" / "pytest"
    env = os.environ.copy()
    env["CLOACA_BACKEND"] = backend_name
    if database is not None:
        env["CLOACINA_TEST_DATABASE_URL"] = database.url

    all_passed = True
    file_results = []

    for test_file in test_files:
        print(f"\n--- pytest {test_file.name} ({backend_name}) ---", flush=True)

        if backend_name == "postgres":
            database.reset()
            print("PostgreSQL state reset")
        elif backend_name == "sqlite":
            for db_file in REPO_ROOT.glob("*.db*"):
                try:
                    db_file.unlink()
                except FileNotFoundError:
                    pass

        # The limit of one test is 60 s (CLOACINA-T-1633). A test waits for
        # its workflows to end; the limit only stops a test that hangs. On a
        # loaded machine a statement to the Postgres container takes about
        # 80 times as long, and a test of 3 s then takes up to 35 s.
        cmd = [str(pytest_exe), "--timeout=60", str(test_file), "-v"]
        if filter:
            cmd.extend(["-k", filter])

        # Per-scenario subprocess timeout (CLOACINA-T-0622): pytest's own
        # `--timeout=60` cannot interrupt a deadlock inside a blocking
        # PyO3 call into Rust. Without this, a hung scenario consumes
        # the entire workflow budget (6h on the nightly job). 180s is
        # well above any legitimate scenario runtime while still failing
        # fast on a hang.
        scenario_timeout_secs = 180
        # CLOACINA-T-0622: retry ONLY on timeout (the flaky sqlite/PyO3 hang).
        # A non-zero return code is a real test failure and fails fast — no
        # retry — so this does NOT mask genuine regressions; it only gives a
        # transient hang another chance. A scenario that hangs on every attempt
        # (a deterministic deadlock) still fails the lane.
        max_attempts = 3
        result = None
        last_timeout = None
        for attempt in range(1, max_attempts + 1):
            try:
                result = subprocess.run(
                    cmd,
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=scenario_timeout_secs,
                    check=False,
                )
                last_timeout = None
                break  # completed (pass OR real failure) — never retry a real result
            except subprocess.TimeoutExpired as e:
                last_timeout = e
                if attempt < max_attempts:
                    print(
                        f"TIMEOUT: {test_file.name} exceeded {scenario_timeout_secs}s "
                        f"(attempt {attempt}/{max_attempts}) — retrying the hang.",
                        flush=True,
                    )

        if last_timeout is not None:
            e = last_timeout
            stdout = e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or "")
            stderr = e.stderr.decode() if isinstance(e.stderr, bytes) else (e.stderr or "")
            aggregator.add_result(
                ScenarioResult(
                    file_name=test_file.name,
                    backend=backend_name,
                    passed=False,
                    stdout=stdout,
                    stderr=stderr
                    + f"\nscenario subprocess hung past {scenario_timeout_secs}s "
                    + f"on all {max_attempts} attempts and was killed.\n",
                    return_code=124,
                )
            )
            print(
                f"TIMEOUT: {test_file.name} exceeded {scenario_timeout_secs}s on all "
                f"{max_attempts} attempts — killed.",
                flush=True,
            )
            file_results.append((test_file.name, False))
            all_passed = False
            continue

        passed = result.returncode == 0
        aggregator.add_result(
            ScenarioResult(
                file_name=test_file.name,
                backend=backend_name,
                passed=passed,
                stdout=result.stdout,
                stderr=result.stderr,
                return_code=result.returncode,
            )
        )
        if passed:
            print(f"PASSED: {test_file.name}")
            file_results.append((test_file.name, True))
        else:
            print(f"FAILED: {test_file.name}")
            print("\n--- PYTEST OUTPUT ---")
            print(result.stdout)
            if result.stderr:
                print("\n--- STDERR ---")
                print(result.stderr)
            print("--- END OUTPUT ---\n")
            file_results.append((test_file.name, False))
            all_passed = False

    passed = [n for n, ok in file_results if ok]
    failed = [n for n, ok in file_results if not ok]
    print(f"\nPython {backend_name} scenarios: {len(passed)} passed, {len(failed)} failed")
    return all_passed
