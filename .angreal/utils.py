"""
Utility functions for Cloacina development.
"""

import logging
import os
import subprocess
import sys
import time
from pathlib import Path

import angreal  # type: ignore

PROJECT_ROOT = Path(angreal.get_root())
DOCKER_COMPOSE_FILE = PROJECT_ROOT / "docker-compose.yaml"

# Set up logging
logging.basicConfig(level=logging.DEBUG)
logger = logging.getLogger(__name__)

def prebuilt_binaries(*names, profile="debug"):
    """True when the job got the binaries from one build job (CLOACINA-T-1374).

    In CI the job `Debug Binaries` builds cloacina-server, cloacina-compiler,
    cloacinactl and cloacina-agent one time for a run. A job that downloads
    them sets `CLOACINA_PREBUILT_BINARIES=1`, and a task then does not run
    `cargo build` for them. Each name must be a file in `target/<profile>/`:
    a missing one stops the task. Without the variable this returns False
    and the task builds, as on a development machine.
    """
    if os.environ.get("CLOACINA_PREBUILT_BINARIES") != "1" or profile != "debug":
        return False
    root = PROJECT_ROOT.parent
    missing = [n for n in names if not (root / "target" / profile / n).is_file()]
    if missing:
        raise RuntimeError(
            "CLOACINA_PREBUILT_BINARIES=1, but target/"
            f"{profile} has no {', '.join(missing)}"
        )
    print(f"Prebuilt binaries (no cargo build): {', '.join(names)}", flush=True)
    return True


class FileOperationError(Exception):
    """Raised when file operations fail."""

def write_file_safe(file_path: Path, content: str, backup: bool = True) -> None:
    """Safely write content to a file, optionally backing up existing content.

    Args:
        file_path: Path to write to
        content: Content to write
        backup: Whether to backup existing file
    """
    try:
        if backup and file_path.exists():
            backup_path = file_path.with_suffix(file_path.suffix + ".bak")
            file_path.rename(backup_path)

        file_path.write_text(content)
    except Exception as e:
        raise FileOperationError(f"Failed to write file {file_path}: {e}")

def get_workspace_version() -> str:
    """Get version from workspace's Cargo.toml.

    Returns:
        Version string from Cargo.toml

    Raises:
        FileOperationError: If Cargo.toml not found or version cannot be extracted
    """
    cargo_toml = Path("Cargo.toml")
    if not cargo_toml.exists():
        raise FileOperationError("Cargo.toml not found")

    try:
        content = cargo_toml.read_text()
        version_line = next(line for line in content.splitlines() if line.startswith("version ="))
        version = version_line.split("=")[1].strip().strip('"')
        return version
    except Exception as e:
        raise FileOperationError(f"Failed to extract version from Cargo.toml: {e}")

def docker_up():
    """Start docker containers for local development."""
    try:
        # Try docker compose first (newer), then fall back to docker-compose
        try:
            subprocess.run(
                ["docker", "compose", "-f", str(DOCKER_COMPOSE_FILE), "up", "-d"],
                check=True
            )
        except (subprocess.CalledProcessError, FileNotFoundError):
            subprocess.run(
                ["docker-compose", "-f", str(DOCKER_COMPOSE_FILE), "up", "-d"],
                check=True
            )
        print("Docker services started successfully.")
    except (subprocess.CalledProcessError, FileNotFoundError) as e:
        print(f"Error starting Docker services: {e}", file=sys.stderr)
        return 1
    return 0


def docker_down(remove_volumes=False):
    """Stop docker containers for local development."""
    try:
        # Try docker compose first (newer), then fall back to docker-compose
        cmd_docker = ["docker", "compose", "-f", str(DOCKER_COMPOSE_FILE), "down"]
        cmd_docker_compose = ["docker-compose", "-f", str(DOCKER_COMPOSE_FILE), "down"]
        if remove_volumes:
            cmd_docker.append("-v")
            cmd_docker_compose.append("-v")

        try:
            subprocess.run(cmd_docker, check=True)
        except (subprocess.CalledProcessError, FileNotFoundError):
            subprocess.run(cmd_docker_compose, check=True)
        print("Docker services stopped successfully.")
    except (subprocess.CalledProcessError, FileNotFoundError) as e:
        print(f"Error stopping Docker services: {e}", file=sys.stderr)
        return 1
    return 0


def docker_clean():
    """Remove docker volumes for clean restart."""
    try:
        # Try docker compose first (newer), then fall back to docker-compose
        try:
            subprocess.run(
                ["docker", "compose", "-f", str(DOCKER_COMPOSE_FILE), "down", "-v"],
                check=True
            )
        except (subprocess.CalledProcessError, FileNotFoundError):
            subprocess.run(
                ["docker-compose", "-f", str(DOCKER_COMPOSE_FILE), "down", "-v"],
                check=True
            )
        print("Docker services and volumes cleaned successfully.")
    except (subprocess.CalledProcessError, FileNotFoundError) as e:
        print(f"Error cleaning Docker volumes: {e}", file=sys.stderr)
        return 1
    return 0

def run_cargo_command(cwd, command_args, check=True, env=None):
    """Run a cargo command in the specified directory.

    Args:
        cwd: Working directory to run the command in
        command_args: List of arguments to pass to cargo
        check: Whether to check the return code (default: True)
        env: Optional environment dict (default: inherit the parent env)

    Returns:
        The return code from the command
    """
    try:
        result = subprocess.run(
            ["cargo"] + command_args,
            cwd=str(cwd),
            check=check,
            env=env,
        )
        return result.returncode
    except subprocess.CalledProcessError as e:
        print(f"Command failed with error: {e}", file=sys.stderr)
        return e.returncode

def run_example_or_tutorial(project_root, example_dir, name, is_test=False, binary=None):
    """Run an example or tutorial with consistent setup.

    Args:
        project_root: Root directory of the project
        example_dir: Directory containing the example/tutorial
        name: Name of the example/tutorial for logging
        is_test: Whether to run as a test (default: False)
        binary: Specific binary to run (default: None)

    Returns:
        The return code from the command
    """
    # Check if this is a tutorial (SQLite-based) or other example (potentially PostgreSQL-based)
    is_tutorial = "tutorial" in example_dir

    # Tutorial-06 (multi-tenancy) needs PostgreSQL for the advanced admin demo.
    # Match the real dir name (`06-multi-tenancy`) — the old `"tutorial-06"`
    # probe never matched, so DATABASE_URL was left unset and the tutorial fell
    # back to :5432 while the dev stack publishes :15432 (connection refused).
    needs_postgres = not is_tutorial or "06-multi-tenancy" in example_dir

    if needs_postgres:
        # For examples and tutorial-06, check if Docker services are running
        try:
            # Try docker compose first (newer), then fall back to docker-compose
            try:
                result = subprocess.run(
                    ["docker", "compose", "-f", str(DOCKER_COMPOSE_FILE), "ps", "--services", "--filter", "status=running"],
                    check=True,
                    capture_output=True,
                    text=True
                )
            except (subprocess.CalledProcessError, FileNotFoundError):
                result = subprocess.run(
                    ["docker-compose", "-f", str(DOCKER_COMPOSE_FILE), "ps", "--services", "--filter", "status=running"],
                    check=True,
                    capture_output=True,
                    text=True
                )
            # If we get here, the command succeeded, but we need to check if any services are actually running
            services_running = bool(result.stdout.strip())
        except subprocess.CalledProcessError:
            services_running = False

        # Only restart Docker if services aren't running
        if not services_running:
            # Clean restart
            exit_code = docker_down(True)
            if exit_code != 0:
                return exit_code

            # Start Docker services
            exit_code = docker_up()
            if exit_code != 0:
                return exit_code

            # Wait for services to be ready
            print("Waiting for services to be ready...")
            time.sleep(10)
    else:
        # For most tutorials, SQLite is used - no Docker setup needed
        print(f"Running {name} (SQLite-based, no database setup required)")

    # The harness owns the DB wiring: the dev stack publishes postgres on
    # host port 15432 (NOT 5432 — that's left to other projects / the user's
    # own DB), while the examples' fallback URLs stay at the user-facing
    # default. Point them at OUR stack explicitly.
    env = os.environ.copy()
    if needs_postgres:
        env["DATABASE_URL"] = "postgres://cloacina:cloacina@localhost:15432/cloacina"

    # Run the example/tutorial
    if is_test:
        return run_cargo_command(
            project_root / example_dir,
            ["test", name, "--", "--nocapture"],
            env=env,
        )
    else:
        cmd = ["run"]
        if binary:
            cmd.extend(["--bin", binary])
        return run_cargo_command(
            project_root / example_dir,
            cmd,
            env=env,
        )

def check_postgres_container_health() -> bool:
    """Check if PostgreSQL container is healthy.

    Returns:
        True if container is healthy, False otherwise
    """
    try:
        result = subprocess.run(
            ["docker", "ps", "--filter", "name=postgres", "--format", "{{.Status}}"],
            capture_output=True,
            text=True, check=False
        )
        return "healthy" in result.stdout
    except Exception:
        return False

def smart_postgres_reset() -> bool:
    """Reset PostgreSQL state.

    This function will:
    1. Try a direct ``psql`` reset (works on macOS CI where Postgres is
       installed via Homebrew and there is no Docker container to `exec`
       into).
    2. Fall back to ``docker exec cloacina-postgres psql`` for the normal
       containerized setup.
    3. Fall back to a container restart if neither reset path succeeds.

    Returns:
        True if reset was successful, False otherwise
    """
    # Step 1: direct psql (no Docker required — used on macOS CI with
    # Homebrew Postgres, and fine anywhere else if libpq's psql is on PATH).
    try:
        env = os.environ.copy()
        env.setdefault("PGPASSWORD", "cloacina")
        direct = subprocess.run(
            [
                "psql",
                "-h", "localhost",
                # The dev stack (Docker on Ubuntu, Homebrew on macOS) publishes
                # postgres on 15432, matching the test fixtures — connect there,
                # not the default 5432, or the reset silently misses and falls
                # through to the Docker path (which doesn't exist on macOS CI).
                "-p", "15432",
                "-U", "cloacina",
                "-d", "cloacina",
                "-c", "DROP SCHEMA public CASCADE; CREATE SCHEMA public;",
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if direct.returncode == 0:
            return True
    except FileNotFoundError:
        # psql binary not present — fall through to docker exec path.
        pass

    try:
        # Step 2: SQL reset via docker exec
        result = subprocess.run(
            [
                "docker", "exec", "cloacina-postgres",
                "psql", "-U", "cloacina", "-d", "cloacina",
                "-c", "DROP SCHEMA public CASCADE; CREATE SCHEMA public;"
            ],
            capture_output=True,
            text=True, check=False
        )

        if result.returncode == 0:
            return True

        # If SQL reset fails, log the error and try container restart
        print(f"SQL reset failed with return code {result.returncode}")
        if result.stdout:
            print("STDOUT:", result.stdout)
        if result.stderr:
            print("STDERR:", result.stderr)
        print("Falling back to container restart...")

        docker_down()
        time.sleep(2)  # Wait for container to fully stop
        if docker_up() != 0:
            return False
        time.sleep(10)  # Wait for container to be ready
        return check_postgres_container_health()

    except Exception as e:
        print(f"Error during PostgreSQL reset: {e}")
        return False
