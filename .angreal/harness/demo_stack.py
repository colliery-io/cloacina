"""The demo stack: `docker/docker-compose.demo.yml` with a server, its
Postgres, its compiler and its agents.

`angreal ui` and two soak lanes use it. With `FLEET_OVERRIDE` the server's
Docker actuator starts the agents, and a lane sets how many with
`harness.fleet_api`.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

from .paths import REPO_ROOT
from .waits import wait_http

DEMO_COMPOSE_FILE = REPO_ROOT / "docker" / "docker-compose.demo.yml"
FLEET_OVERRIDE = REPO_ROOT / "docker" / "docker-compose.demo.fleet.yml"
DEMO_URL = "http://localhost:8080"
DEMO_BOOTSTRAP_KEY = "clk_demo_bootstrap_key_0001"
# A container that the actuator of this stack started: the label is on the
# containers of each server on the daemon, and only this stack uses the network
# (`FLEET_OVERRIDE`).
_OWN_AGENTS = ("--filter", "label=cloacina.managed", "--filter", "network=cloacina-demo-fleet-net")


def demo_compose(
    *args: str, overrides: tuple[Path, ...] = (), check: bool = False, capture: bool = False
) -> subprocess.CompletedProcess:
    """Run `docker compose` on the demo stack. `overrides`: more compose files."""
    files = [part for file in (DEMO_COMPOSE_FILE, *overrides) for part in ("-f", str(file))]
    return subprocess.run(
        ["docker", "compose", *files, *args], cwd=REPO_ROOT, check=check, capture_output=capture, text=True
    )


def wait_demo_server(timeout_s: float) -> bool:
    """Wait until the server of the demo stack answers on `/health`."""
    return wait_http(f"{DEMO_URL}/health", timeout_s, interval_s=2, request_timeout_s=10)


def managed_agents(tenant: str | None = None, stopped: bool = False) -> list[str]:
    """The ids of the agent containers that the actuator of this stack started,
    for one tenant or for all. `stopped` also gives the containers that ended."""
    scope = ["--filter", f"label=cloacina.tenant={tenant}"] if tenant else []
    return subprocess.run(
        ["docker", "ps", "-aq" if stopped else "-q", *_OWN_AGENTS, *scope],
        capture_output=True, text=True, check=False,
    ).stdout.split()


def remove_managed_agents() -> int:
    """Remove the agent containers that the actuator of this stack started: they
    are not in the compose project, so `down` leaves them. Returns how many there
    were."""
    agents = managed_agents(stopped=True)
    if agents:
        subprocess.run(["docker", "rm", "-f", *agents], check=False)
    return len(agents)
