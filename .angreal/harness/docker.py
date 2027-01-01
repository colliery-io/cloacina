"""The backing services of `.angreal/docker-compose.yaml`.

One project (`cloacina-dev`) serves each checkout on a machine. So a lane
starts what is missing, and never stops, recreates or empties a service: a
different run can use it. `angreal services` stops the services, and
`remove_dev_services` is the only code that removes their volumes.
"""

from __future__ import annotations

import subprocess

from .paths import DEV_COMPOSE_FILE

# Each service of the dev compose file.
DEV_SERVICES = ("postgres", "mysql", "kafka", "dex")


def dev_compose(*args: str, **kwargs) -> subprocess.CompletedProcess:
    """Run `docker compose` on the dev compose file. The result is not checked."""
    return subprocess.run(
        ["docker", "compose", "-f", str(DEV_COMPOSE_FILE), *args], check=False, **kwargs
    )


def start_dev_services(*services: str, wait: bool = False) -> None:
    """Start the named dev services, or all with no name.

    A service that runs already stays as it is. `wait` blocks until each
    service is healthy.
    """
    args = ["up", "-d", "--no-recreate", *(["--wait"] if wait else []), *services]
    if dev_compose(*args).returncode != 0:
        raise RuntimeError(
            f"the dev services did not start ({', '.join(services) or 'all'}). "
            "If a port is in use, find its owner with `lsof -iTCP:<port> -sTCP:LISTEN`."
        )


def stop_dev_services() -> int:
    """Stop the dev services and keep their volumes. Returns the exit code."""
    return dev_compose("down").returncode


def remove_dev_services(orphans: bool = False) -> int:
    """Stop the dev services and REMOVE their volumes, with each database in
    them. For `angreal services` and `angreal purge` only: a test makes a
    database of its own (`harness.postgres.run_database`). `orphans` also
    removes the containers of the project that the compose file does not name."""
    return dev_compose("down", "-v", *(["--remove-orphans"] if orphans else [])).returncode
