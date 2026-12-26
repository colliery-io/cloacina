"""A live fleet stack for the fleet e2e tests: Postgres, `cloacina-server` with
every task sent to the fleet, `cloacina-compiler`, and agents on demand.

Use it as a context manager. It stops every process on exit and prints the
logs when the body raises.

An agent takes its tenant from its API key, and dispatch only picks an agent of
the task's tenant. So `start_agent` gives the agent a key scoped to a tenant.
The key has the role `agent` (CLOACINA-T-1055): no other role, and not the
bootstrap admin key, may register an agent.
"""

import os
import subprocess
import tempfile
import time
from pathlib import Path

from .api import request_json
from .binaries import binary, build_binaries
from .cloacinactl import require_build, set_profile, upload_package
from .fixtures import replace_in_files, stage_fixture
from .paths import FIXTURES, REPO_ROOT
from .postgres import RunDatabase, run_database
from .processes import log_text, require_free_ports, spawn, stop_process
from .services import server_command, start_compiler, wait_compiler, wait_server

# `CLOACINA_E2E_DATABASE_URL`: a database that is already up and empty (the
# Postgres service container of the manual measurement job). Without it the
# stack makes a database of its own on the compose Postgres.
EXTERNAL_DB_URL = os.environ.get("CLOACINA_E2E_DATABASE_URL")


class FleetStack:
    """The stack. `home` holds the logs and the configuration of `cloacinactl`."""

    def __init__(
        self, name: str, server_port: int, compiler_port: int, server_env: dict | None = None
    ):
        """`server_env`: environment variables for the server process only."""
        self.name = name
        self.server_env = dict(server_env or {})
        self.bootstrap_key = f"test-bootstrap-{name}"
        self.server_bind = f"127.0.0.1:{server_port}"
        self.compiler_bind = f"127.0.0.1:{compiler_port}"
        self.server_url = f"http://{self.server_bind}"
        self.compiler_url = f"http://{self.compiler_bind}"
        self.ports = (server_port, compiler_port)
        self.home = Path(tempfile.mkdtemp(prefix=f"{name}-"))
        self._procs: list[subprocess.Popen] = []
        self._agents = 0
        # The agent processes, in start order (the fleet workers e2e reads a
        # process id and stops an agent for a while).
        self.agent_procs: list[subprocess.Popen] = []
        # The database of the stack, from `__enter__` on.
        self.database: RunDatabase
        self._own_database = None

    # -- lifecycle ---------------------------------------------------------

    def __enter__(self):
        build_binaries("cloacina-server", "cloacina-compiler", "cloacinactl", "cloacina-agent")
        if EXTERNAL_DB_URL is None:
            self._own_database = run_database(self.name)
            self.database = self._own_database.__enter__()
        else:
            self.database = RunDatabase(EXTERNAL_DB_URL)
        try:
            self._start()
        except BaseException as error:
            self.__exit__(type(error), error, error.__traceback__)
            raise
        return self

    def _start(self):
        """Start the server and the compiler, and point `cloacinactl` at them."""
        require_free_ports(*self.ports)
        print(f"{self.name} home: {self.home}")

        self._server_argv = server_command(
            self.home, self.database.url, self.server_bind, self.bootstrap_key, "--verbose"
        )
        self._server_env = {**os.environ, "CLOACINA_DEFAULT_EXECUTOR": "fleet", **self.server_env}
        self._server_starts = 1
        self.server = self._spawn("server.log", self._server_argv, self._server_env)
        wait_server(self.server_bind, self.server)
        print("  ok: server up, default executor = fleet")

        # A bundled provider has crates.io version deps: it builds against the
        # crates of this checkout.
        compiler = start_compiler(
            self.home, self.database.url, self.compiler_bind, "--dev-workspace", str(REPO_ROOT), "--verbose"
        )
        self._procs.append(compiler)
        wait_compiler(self.compiler_bind, compiler)
        print("  ok: compiler up")
        set_profile(self.home, self.server_url, self.bootstrap_key, self.compiler_bind)

    def __exit__(self, exc_type, exc, tb):
        if exc_type is not None:
            for name in ("server.log", "compiler.log"):
                self.dump(name)
            for i in range(self._agents):
                self.dump(f"agent-{i + 1}.log")
        for proc in reversed(self._procs):
            stop_process(proc)
        if self._own_database is not None:
            self._own_database.__exit__(None, None, None)
        return False

    def restart_server(self) -> None:
        """Kill the server (SIGKILL, no drain) and start it again with the
        same arguments. The new server writes `server-<n>.log`."""
        self.server.kill()
        self.server.wait(timeout=10)
        self._server_starts += 1
        self.server = self._spawn(f"server-{self._server_starts}.log", self._server_argv, self._server_env)
        wait_server(self.server_bind, self.server)

    def _spawn(self, log_name: str, argv: list[str], env: dict) -> subprocess.Popen:
        proc = spawn(argv, self.home / log_name, env)
        self._procs.append(proc)
        return proc

    # -- actions -----------------------------------------------------------

    def compile_fixture(self, fixture: str, timeout_s: float = 900.0, replace: dict | None = None) -> dict:
        """Publish a fixture and wait for its build. A Rust fixture is staged
        (its `__WORKSPACE__` paths rewritten); a Python fixture (no
        `Cargo.toml`) is packed as it is. `replace` changes text of the
        staged `package.toml` (a Rust fixture only). Returns what `package
        inspect` says of the built version."""
        if (FIXTURES / fixture / "Cargo.toml").exists():
            fixture_dir = stage_fixture(self.home, fixture)
            manifest = fixture_dir / "package.toml"
            for old in replace or {}:
                assert old in manifest.read_text(), f"{fixture}/package.toml has no {old!r}"
            replace_in_files([manifest], replace or {})
        else:
            assert not replace, "replace is for a staged Rust fixture"
            fixture_dir = FIXTURES / fixture
        print("  compiling fixture (first run: ~5-10 min cold build; cached: <30s)")
        body = self.publish(fixture_dir, timeout_s)
        print("  ok: workflow compiled")
        return body

    def publish(self, package_dir: Path, timeout_s: float = 900.0) -> dict:
        """Upload the folder of a package and wait for its build. Returns what
        `package inspect` says of the built version."""
        return require_build(self.home, upload_package(self.home, package_dir), timeout_s)

    def create_tenant(self, tenant: str) -> None:
        """Create a tenant with the bootstrap key."""
        self.api("POST", "/v1/tenants", {"name": tenant})
        print(f"  ok: tenant {tenant} created")

    def mint_agent_key(self, tenant: str) -> str:
        """A key of `tenant` with the role `agent`: the only role that may
        register an agent."""
        body = self.api("POST", f"/v1/tenants/{tenant}/keys", {"name": f"{self.name}-agent", "role": "agent"})
        return body["key"]

    def start_agent(
        self,
        tenant: str = "public",
        max_concurrency: int = 2,
        env: dict | None = None,
        pool: str | None = None,
        cpu: str | None = None,
        memory: str | None = None,
    ):
        """Start one agent with an `agent` key scoped to `tenant`. Returns its
        log path.

        `pool` puts the agent in an agent pool (`--pool`). `cpu` and `memory`
        are the totals it reports (`--cpu`, `--memory`, Kubernetes quantities);
        with neither it reports none and is packed by its slots only.
        """
        self._agents += 1
        log_name = f"agent-{self._agents}.log"
        agent_env = os.environ.copy()
        agent_env.update(env or {})
        # The agent refuses a key on its command line (CLOACINA-T-1256).
        agent_env["CLOACINA_API_KEY"] = self.mint_agent_key(tenant)
        proc = self._spawn(
            log_name,
            [
                binary("cloacina-agent"),
                "--server", self.server_url,
                "--max-concurrency", str(max_concurrency),
                *(["--pool", pool] if pool else []),
                *(["--cpu", cpu] if cpu else []),
                *(["--memory", memory] if memory else []),
            ],
            agent_env,
        )
        self.agent_procs.append(proc)
        time.sleep(3.0)
        if proc.poll() is not None:
            self.dump(log_name)
            raise AssertionError(f"agent exited early: code={proc.returncode}")
        size = f", pool {pool or 'default'}, cpu {cpu}, memory {memory}" if (pool or cpu or memory) else ""
        print(f"  ok: agent registered (tenant {tenant}, capacity {max_concurrency}{size})")
        return self.home / log_name

    def api(self, method: str, path: str, body: dict | None = None) -> dict:
        """One call with the bootstrap key. Returns the JSON body; a status of
        4xx or 5xx raises `urllib.error.HTTPError`."""
        return request_json(method, f"{self.server_url}{path}", self.bootstrap_key, body)

    def tasks(self, execution_id: str, tenant: str = "public") -> list[dict]:
        """The tasks of an execution."""
        return self.api("GET", f"/v1/tenants/{tenant}/executions/{execution_id}/tasks")["tasks"]

    # -- reactors ----------------------------------------------------------

    def assignment(self, reactor: str) -> dict | None:
        """The owner agent, the epoch and the checkpoint of a reactor of the
        tenant `public`. None while the reactor has no row."""
        rows = self.database.rows(
            # CLOACINA-T-1379: the owner and the epoch are global; the
            # checkpoint is a row of the tenant's schema.
            "select coalesce(a.agent_id, ''), a.epoch, coalesce(c.version, 0), "
            "coalesce(octet_length(c.state), 0) "
            "from cloacina_global.reactor_assignments a "
            "left join public.reactor_checkpoints c "
            "on c.tenant_id = a.tenant_id and c.reactor_name = a.reactor_name "
            f"where a.reactor_name = '{reactor}'"
        )
        if not rows:
            return None
        agent, epoch, version, size = rows[0]
        return {"agent": agent or None, "epoch": int(epoch), "version": int(version), "size": int(size)}

    def reactors(self) -> dict[str, dict]:
        """The reactors that the API lists, by name."""
        return {r["name"]: r for r in self.api("GET", "/v1/health/reactors")["items"]}

    def accumulator(self, name: str) -> dict:
        """What the API says of an accumulator, or an empty dict."""
        items = self.api("GET", "/v1/health/accumulators")["items"]
        return next((a for a in items if a["name"] == name), {})

    # -- logs --------------------------------------------------------------

    def log_text(self, name: str) -> str:
        """The text of a log, with the terminal colour codes removed."""
        return log_text(self.home / name)

    def dump(self, name: str) -> None:
        """Print the end of a log."""
        try:
            print(f"--- {name} (tail) ---\n{self.log_text(name)[-6000:]}\n--- end {name} ---")
        except Exception as exc:
            print(f"(failed to read {name}: {exc})")
