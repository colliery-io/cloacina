"""
Service management tasks for Cloacina.
"""

import shutil
from pathlib import Path

import angreal  # type: ignore
from harness.docker import remove_dev_services, start_dev_services, stop_dev_services
from test._python_utils import scrub_python_artifacts

# Define command group
services = angreal.command_group(name="services", about="commands for managing backing services")


@services()
@angreal.command(
    name="up",
    about="start backing services for local development",
    when_to_use=["starting development", "running tests", "local database access"],
    when_not_to_use=["production environments", "CI runners", "when services already running"]
)
def up():
    """Start backing services for local development."""
    start_dev_services()
    return 0


@services()
@angreal.command(
    name="down",
    about="stop backing services",
    when_to_use=["ending development session", "freeing system resources", "troubleshooting"],
    when_not_to_use=["during active development", "when other processes depend on services"]
)
@angreal.argument(
    name="volumes",
    long="volumes",
    help="also remove persistent data volumes",
    takes_value=False,
    is_flag=True
)
def down(volumes=False):
    """Stop backing services."""
    return remove_dev_services() if volumes else stop_dev_services()


@services()
@angreal.command(
    name="reset",
    about="reset local services (stop and restart)",
    when_to_use=["fixing service issues", "starting fresh", "after configuration changes"],
    when_not_to_use=["during active development", "when services are working correctly"],
    tool=angreal.ToolDescription(
        "Stop and restart backing services. With `--clean`, removes persistent volumes, "
        "which destroys Postgres data. Do not run with --clean if another contributor has "
        "local fixtures loaded.",
        risk_level="destructive",
    ),
)
@angreal.argument(
    name="clean",
    long="clean",
    help="also clean persistent data volumes",
    takes_value=False,
    is_flag=True
)
def reset(clean=False):
    """Reset local services (stop and restart)."""
    exit_code = remove_dev_services() if clean else stop_dev_services()
    if exit_code != 0:
        return exit_code

    start_dev_services()
    return 0


@services()
@angreal.command(
    name="clean",
    about="stop and remove services including volumes",
    when_to_use=["complete cleanup", "fixing persistent issues", "freeing disk space"],
    when_not_to_use=["preserving data", "during active development", "quick resets"],
    tool=angreal.ToolDescription(
        "Stop docker services, remove their persistent volumes, and delete all `target/` "
        "directories across the workspace and examples. Destroys local databases and "
        "cached build artifacts.",
        risk_level="destructive",
    ),
)
def clean():
    """Stop and remove services including volumes."""
    # First clean docker resources
    exit_code = remove_dev_services()
    if exit_code != 0:
        return exit_code

    # Remove root target directory
    project_root = Path(angreal.get_root()).parent
    root_target = project_root / "target"
    if root_target.exists():
        shutil.rmtree(root_target)

    # Remove target directories in examples
    examples_dir = project_root / "examples"
    if examples_dir.exists():
        for example_dir in examples_dir.iterdir():
            if example_dir.is_dir():
                target_dir = example_dir / "target"
                if target_dir.exists():
                    shutil.rmtree(target_dir)

    return 0


@services()
@angreal.command(
    name="purge",
    about="deep clean — docker services, target dirs, cargo artifacts, Python venvs",
    when_to_use=["complete project reset", "fixing build issues", "freeing maximum disk space"],
    when_not_to_use=["preserving development state", "during active work", "quick cleanups"],
    tool=angreal.ToolDescription(
        "Destroys all local state: stops docker services and removes volumes, deletes "
        "every `target/` directory, scrubs Python build artifacts and virtualenvs. "
        "Nothing survives. Intended only when the tree is wedged and a from-scratch "
        "rebuild is acceptable.",
        risk_level="destructive",
    ),
)
def purge():
    """Deep clean docker + target dirs + Python artifacts."""
    print("Starting complete project purge...")

    print("\n=== Cleaning Docker services and target dirs ===")
    docker_result = clean()
    if docker_result != 0:
        print("Warning: services clean failed, continuing with other cleanup...")

    print("\n=== Running deep Python artifact scrub ===")
    scrub_result = scrub_python_artifacts(deep=True)

    if docker_result != 0 or scrub_result != 0:
        return 1

    print("\n=== Purge complete ===")
    return 0
