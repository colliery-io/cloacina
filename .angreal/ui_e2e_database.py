"""The database of the UI acceptance lane, `angreal test ui-e2e` (CLOACINA-T-1637).

The lane needs an empty database. Before, it dropped the database `cloacina`
of the compose Postgres (host port 15432), which other work on the same
machine uses, and it had no option for another one.

Two cases:

- No address is given. The lane uses its own database, LANE_DATABASE, in the
  compose Postgres. It drops and creates that database, and no other one.
- The caller gives an address, with `--database-url` or with the variable
  VARIABLE. The database is the caller's: the lane does not start the compose
  Postgres, and it drops and creates nothing.

This module has no `angreal` import, so that a unit test can read it
(scripts/tests/test_ui_e2e_database.py).
"""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from urllib.parse import urlsplit

VARIABLE = "CLOACINA_UI_E2E_DATABASE_URL"
# The database of the lane in the compose Postgres. Not `cloacina`: that one
# is the database of the dev services and of the other test lanes.
LANE_DATABASE = "cloacina_ui_e2e"
COMPOSE_URL = f"postgres://cloacina:cloacina@localhost:15432/{LANE_DATABASE}"


@dataclass(frozen=True)
class LaneDatabase:
    """Where the lane runs. `owned`: the lane makes the database and drops it."""

    url: str
    owned: bool


def choose(option: str | None, environ: Mapping[str, str]) -> LaneDatabase:
    """The database of one run: the option, then the variable, then the lane's own."""
    named = option or environ.get(VARIABLE)
    if not named:
        return LaneDatabase(url=COMPOSE_URL, owned=True)
    parts = urlsplit(named)
    if parts.scheme not in ("postgres", "postgresql") or not parts.hostname \
            or not parts.path.strip("/"):
        raise ValueError(
            "the database address must be postgres://USER:PASSWORD@HOST:PORT/DATABASE"
        )
    return LaneDatabase(url=named, owned=False)


def reset_sql(tenant_roles: Sequence[str]) -> list[str]:
    """The psql arguments that make the lane's own database empty.

    A tenant role is cluster-wide: DROP DATABASE leaves it, and the next
    `POST /v1/tenants` then fails at `CREATE USER` (CLOACINA-T-0937). So the
    roles of the lane's tenants go with the database. PostgreSQL refuses to
    drop a role that a different database uses; with ON_ERROR_STOP the reset
    then fails, before the lane builds on a state it did not make.
    """
    args = ["-v", "ON_ERROR_STOP=1",
            "-c", f"DROP DATABASE IF EXISTS {LANE_DATABASE} WITH (FORCE);"]
    for role in tenant_roles:
        args += ["-c", f"DROP ROLE IF EXISTS {role};"]
    return args + ["-c", f"CREATE DATABASE {LANE_DATABASE} OWNER cloacina;"]
