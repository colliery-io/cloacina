import subprocess
import sys

import angreal  # type: ignore
from harness.output import print_final_success, print_section_header

test = angreal.command_group(name="test", about="Cloacina test suites (unit, integration, e2e, soak)")


@test()
@angreal.command(
    name="unit",
    about="run unit tests",
    when_to_use=["testing core functionality", "validating changes", "CI/CD pipelines"],
    when_not_to_use=["integration testing", "end-to-end testing", "performance testing"]
)
@angreal.argument(
    name="filter",
    required=False,
    help="filter tests by name pattern"
)
@angreal.argument(
    name="backend",
    long="backend",
    required=False,
    help="(ignored) backend parameter for CI compatibility - tests run with both backends"
)
@angreal.argument(
    name="only",
    long="only",
    required=False,
    help="run one part: 'cloacina' (with cloacina-workflow and cloacina-storage) or 'cloacinactl'. Default: both"
)
def unit(filter=None, backend=None, only=None):
    """Run unit tests (tests embedded in src/ modules only).

    Tests are compiled once with both PostgreSQL and SQLite backends enabled.
    The --backend parameter is accepted for CI compatibility but ignored.
    """

    if only not in (None, "cloacina", "cloacinactl"):
        raise RuntimeError(f"--only is cloacina or cloacinactl, not {only}")
    print_section_header("Running unit tests")
    if only != "cloacinactl":
        _cloacina_tests(filter)
    if only != "cloacina":
        _cloacinactl_tests(filter)
    print_final_success("All unit tests passed!")


def _cloacina_tests(filter):
    """The unit tests and the doc tests of cloacina-workflow, then the unit
    tests of cloacina and of its storage layer, cloacina-storage."""

    # Run cloacina-workflow unit tests first (minimal crate, no features needed)
    print("Running cloacina-workflow unit tests...")
    workflow_cmd = ["cargo", "test", "-p", "cloacina-workflow", "--tests"]
    if filter:
        workflow_cmd.append(filter)

    try:
        subprocess.run(workflow_cmd, check=True)
    except subprocess.CalledProcessError as e:
        print(f"cloacina-workflow unit tests failed with error: {e}", file=sys.stderr)
        raise RuntimeError(f"Unit tests failed with return code {e.returncode}")

    # Doc tests of cloacina-workflow (CLOACINA-T-1038). `--doc` cannot be
    # combined with `--lib`, so it is its own run. No other lane runs them.
    if not filter:
        print("Running cloacina-workflow doc tests...")
        try:
            subprocess.run(["cargo", "test", "-p", "cloacina-workflow", "--doc"], check=True)
        except subprocess.CalledProcessError as e:
            print(f"cloacina-workflow doc tests failed with error: {e}", file=sys.stderr)
            raise RuntimeError(f"Doc tests failed with return code {e.returncode}")

    # Run the unit tests of cloacina and cloacina-storage
    print("Running cloacina and cloacina-storage unit tests...")
    cmd = [
        "cargo", "test", "-p", "cloacina", "-p", "cloacina-storage", "--lib",
        "--features", "postgres,sqlite,macros",
    ]
    if filter:
        cmd.append(filter)

    try:
        subprocess.run(cmd, check=True)
    except subprocess.CalledProcessError as e:
        print(f"Unit tests failed with error: {e}", file=sys.stderr)
        raise RuntimeError(f"Unit tests failed with return code {e.returncode}")


def _cloacinactl_tests(filter):
    """The tests of cloacinactl."""
    # Run cloacinactl unit tests. Previously in NO lane at all — two scaffold
    # tests sat failing for three minors with CI green (found during 0.10.0
    # release prep). Feature set mirrors the distributed CLI build.
    print("Running cloacinactl unit tests...")
    ctl_cmd = [
        "cargo", "test", "-p", "cloacinactl",
        "--no-default-features", "--features", "postgres,sqlite",
    ]
    if filter:
        ctl_cmd.append(filter)

    try:
        subprocess.run(ctl_cmd, check=True)
    except subprocess.CalledProcessError as e:
        print(f"cloacinactl unit tests failed with error: {e}", file=sys.stderr)
        raise RuntimeError(f"Unit tests failed with return code {e.returncode}")
