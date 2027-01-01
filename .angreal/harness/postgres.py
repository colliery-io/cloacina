"""A database for each run, on the Postgres of the dev services.

`run_database` makes a database with a name of its own, gives its URL, and
drops it at the end, after a failure too. So two runs at the same time do not
share data, and no run needs an empty server.

A Postgres role belongs to the server and not to a database. A lane that
creates tenants leaves roles, and the next `POST /v1/tenants` with that name
then fails (CLOACINA-T-0937). So the end of a run also drops the roles that
the run's database used. A run that was killed drops nothing: the next run of
the same lane drops what it left.

`CLOACINA_DEV_POSTGRES=HOST:PORT` puts the databases on a server of the caller,
which has the superuser `cloacina` with the password `cloacina`. A run then
starts no Postgres and leaves the dev Postgres alone. Use it for tests that make
many connections or roles, beside other sessions (CLOACINA-T-1694).
"""

from __future__ import annotations

import contextlib
import os
import re
import shutil
import subprocess
import time
import uuid
from collections.abc import Iterator, Sequence
from dataclasses import dataclass
from urllib.parse import urlsplit

from .docker import DEV_SERVICES, start_dev_services

# Not 5432: that port is for the user's own databases.
DEV_SERVER = "localhost:15432"
SERVER_VARIABLE = "CLOACINA_DEV_POSTGRES"


def server_address(value: str) -> tuple[str, int]:
    """The host and the port in `HOST:PORT`."""
    host, _, port = value.rpartition(":")
    if not host or not port.isdigit():
        raise ValueError(f"{SERVER_VARIABLE} is HOST:PORT, not `{value}`")
    return host, int(port)


HOST, PORT = server_address(os.environ.get(SERVER_VARIABLE) or DEV_SERVER)
USER = "cloacina"
PASSWORD = "cloacina"
CONTAINER = "cloacina-postgres"
# The roles that every database on the server shares: the user, and the roles
# of `public` that a server of 0.15 makes. The roles of this release hold the
# database in their name, so they go with the database of a run
# (CLOACINA-T-1714).
SHARED_ROLES = (USER, "public$build", "public$server")


def database_url(database: str) -> str:
    """The URL of a database on the Postgres of the runs. No other code builds it."""
    return f"postgres://{USER}:{PASSWORD}@{HOST}:{PORT}/{database}"


def psql_command(url: str, args: Sequence[str]) -> list[str]:
    """The `psql` command for a URL: the program of this machine, or the one
    in the dev Postgres container when this machine has none."""
    if shutil.which("psql"):
        return ["psql", "-X", url, *args]
    parts = urlsplit(url)
    if (parts.hostname, parts.port) != server_address(DEV_SERVER):
        raise RuntimeError(f"psql is not on PATH, and {parts.hostname}:{parts.port} is not the dev Postgres")
    return ["docker", "exec", CONTAINER, "psql", "-X", "-U", USER, "-d", parts.path.lstrip("/"), *args]


def _run_sql(url: str, *statements: str) -> subprocess.CompletedProcess:
    # One `-c` for each statement: CREATE DATABASE cannot run in the one
    # transaction that a `-c` with two statements uses.
    args = ["-v", "ON_ERROR_STOP=1", "-At", "-F", "\t"]
    for statement in statements:
        args += ["-c", statement]
    return subprocess.run(psql_command(url, args), capture_output=True, text=True, check=False)


def _checked_sql(url: str, *statements: str) -> str:
    done = _run_sql(url, *statements)
    if done.returncode != 0:
        raise RuntimeError(f"psql exited {done.returncode}: {done.stderr.strip()}\n{'; '.join(statements)}")
    return done.stdout


def sql_text(url: str, statement: str) -> str:
    """Run one statement. Returns the output of `psql` with no space at its
    ends: one line for each row, a tab between two columns. A failed statement
    raises with its error."""
    return _checked_sql(url, statement).strip()


def sql_rows(url: str, statement: str) -> list[list[str]]:
    """Run one query. Returns its rows, each one a list of text columns. An
    empty column, or a NULL, is an empty text."""
    return [line.split("\t") for line in _checked_sql(url, statement).splitlines() if line]


@dataclass(frozen=True)
class RunDatabase:
    """The database of one run."""

    url: str

    @property
    def name(self) -> str:
        """The name of the database."""
        return urlsplit(self.url).path.lstrip("/")

    def text(self, statement: str) -> str:
        """See `sql_text`."""
        return sql_text(self.url, statement)

    def rows(self, statement: str) -> list[list[str]]:
        """See `sql_rows`."""
        return sql_rows(self.url, statement)

    def reset(self) -> None:
        """Make the database empty again, for the next test of the run."""
        _drop(self.name)
        _admin_sql(f'CREATE DATABASE "{self.name}" OWNER {USER}')


def named_database(url: str) -> RunDatabase:
    """A database that the caller names (CLOACINA-T-1637). A lane uses it as
    it is: it starts no Postgres, and it does not make, empty or drop the
    database. The caller gives an empty database."""
    parts = urlsplit(url)
    if parts.scheme not in ("postgres", "postgresql") or not parts.hostname or not parts.path.strip("/"):
        raise ValueError(
            f"`{url}` is not the address of a PostgreSQL database: "
            "give postgres://USER:PASSWORD@HOST:PORT/DATABASE"
        )
    return RunDatabase(url)


def wait_until_stable(consecutive: int = 3, attempts: int = 60, interval: float = 1.0) -> None:
    """Wait until the Postgres of the runs answers `consecutive` times in a row.

    A new container starts Postgres, runs its init and starts it again, so one
    answer can come before that restart, and the next connection then fails
    (CLOACINA-T-0806).
    """
    streak = 0
    for _ in range(attempts):
        streak = streak + 1 if _run_sql(database_url("postgres"), "SELECT 1").returncode == 0 else 0
        if streak >= consecutive:
            return
        time.sleep(interval)
    raise RuntimeError(
        f"Postgres on port {PORT} not stably ready after {attempts} checks "
        f"(needed {consecutive} consecutive answers)"
    )


# The names that `new_database_name` makes. Nothing else is ever dropped.
_RUN_DATABASE = re.compile(r"cloacina_[a-z0-9_]+_\d+_[0-9a-f]{8}")


def _name_prefix(label: str) -> str:
    slug = re.sub(r"[^a-z0-9]+", "_", label.lower()).strip("_")
    return f"cloacina_{slug[:30]}_"


def new_database_name(label: str) -> str:
    """A database name for one run: the label, the process and a random part.
    Two runs of one lane get two names."""
    return f"{_name_prefix(label)}{os.getpid()}_{uuid.uuid4().hex[:8]}"


def abandoned_databases(label: str, names: Sequence[str]) -> list[str]:
    """The databases in `names` that a run of `label` made and did not drop:
    the process in the name does not run any more."""
    pattern = re.compile(re.escape(_name_prefix(label)) + r"(\d+)_[0-9a-f]{8}")
    found = [(name, pattern.fullmatch(name)) for name in names]
    return [name for name, match in found if match and not _process_runs(int(match.group(1)))]


def _process_runs(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


@contextlib.contextmanager
def run_database(
    label: str, services: Sequence[str] = ("postgres",), start: bool = True
) -> Iterator[RunDatabase]:
    """Make a database for this run and drop it at the end.

    `services`: the dev services to start, `()` for all.
    `start`: False when the caller runs Postgres itself.
    """
    if start:
        _start_services(services)
    wait_until_stable()
    existing = [name for (name,) in sql_rows(database_url("postgres"), "SELECT datname FROM pg_database")]
    for name in abandoned_databases(label, existing):
        print(f"Dropping {name}: the run that made it was killed", flush=True)
        _drop(name)
    database = RunDatabase(database_url(new_database_name(label)))
    print(f"Database of this run: {database.name}", flush=True)
    _admin_sql(f'CREATE DATABASE "{database.name}" OWNER {USER}')
    try:
        yield database
    finally:
        try:
            _drop(database.name)
        except RuntimeError as error:
            print(f"The database {database.name} is still there: {error}", flush=True)


def _start_services(services: Sequence[str]) -> None:
    """Start the dev services of a run, `()` for all, but no Postgres when the
    caller gave a server."""
    if (HOST, PORT) == server_address(DEV_SERVER):
        start_dev_services(*services)
        return
    print(f"Postgres of this run: {HOST}:{PORT} ({SERVER_VARIABLE})", flush=True)
    others = [service for service in services or DEV_SERVICES if service != "postgres"]
    if others:
        start_dev_services(*others)


def _admin_sql(*statements: str) -> None:
    _checked_sql(database_url("postgres"), *statements)


def _drop(name: str) -> None:
    """Drop a run's database and the roles that only it used."""
    if not _RUN_DATABASE.fullmatch(name):
        raise ValueError(f"{name} is not the database of a run")
    # The server keeps which roles own something, or have a right, in a
    # database. That list is empty after the drop, so read it before.
    shared = ", ".join(f"'{role}'" for role in SHARED_ROLES)
    roles = sql_rows(
        database_url("postgres"),
        "SELECT DISTINCT r.rolname FROM pg_shdepend s "
        "JOIN pg_database d ON d.oid = s.dbid OR (s.classid = 'pg_database'::regclass AND s.objid = d.oid) "
        "JOIN pg_roles r ON s.refclassid = 'pg_authid'::regclass AND r.oid = s.refobjid "
        f"WHERE d.datname = '{name}' AND r.rolname !~ '^pg_' AND r.rolname NOT IN ({shared})",
    )
    _admin_sql(f'DROP DATABASE IF EXISTS "{name}" WITH (FORCE)')
    for (role,) in roles:
        # A role that a different database uses stays: Postgres refuses.
        _run_sql(database_url("postgres"), f'DROP ROLE IF EXISTS "{role}"')
