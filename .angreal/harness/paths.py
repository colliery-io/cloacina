"""Folders and files of the repository that the harness uses."""

from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ANGREAL_DIR = REPO_ROOT / ".angreal"
FIXTURES = REPO_ROOT / "examples" / "fixtures"

# The backing services for development: Postgres, MySQL, Kafka and Dex.
DEV_COMPOSE_FILE = ANGREAL_DIR / "docker-compose.yaml"
