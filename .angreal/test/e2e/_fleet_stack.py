"""A live fleet stack for the fleet e2e tests: Postgres, `cloacina-server` with
every task sent to the fleet, `cloacina-compiler`, and agents on demand.

Use it as a context manager. It stops every process on exit and prints the
logs when the body raises.

An agent takes its tenant from its API key, and dispatch only picks an agent of
the task's tenant. So `start_agent` gives the agent a key scoped to a tenant.
The key has the role `agent` (CLOACINA-T-1055): no other role, and not the
bootstrap admin key, may register an agent.
"""

import json
import os
import re
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path

from harness.postgres import RunDatabase, run_database

from .compiler import (
    BIN_DIR,
    CARGO_PROFILE_ARGS,
    FIXTURES,
    PROFILE,
    REPO_ROOT,
    _assert_ports_free,
    _cloacinactl,
    _kill,
    _poll_build_status,
    _stage_fixture,
    _upload,
    _wait_http,
)

# `CLOACINA_E2E_DATABASE_URL`: a database that is already up and empty (the
# Postgres service container of the manual measurement job). Without it the
# stack makes a database of its own on the compose Postgres.
EXTERNAL_DB_URL = os.environ.get("CLOACINA_E2E_DATABASE_URL")
_ANSI = re.compile(r"\x1b\[[0-9;]*m")


def build_binaries():
    from utils import prebuilt_binaries

    if prebuilt_binaries(
        "cloacina-server", "cloacina-compiler", "cloacinactl", "cloacina-agent", profile=PROFILE
    ):
        return
    print(f"Building cloacina-server + cloacina-compiler + cloacinactl + cloacina-agent ({PROFILE})...")
    for pkg in ("cloacina-server", "cloacina-compiler", "cloacinactl", "cloacina-agent"):
        subprocess.run(["cargo", "build", *CARGO_PROFILE_ARGS, "-p", pkg], cwd=REPO_ROOT, check=True)


class FleetStack:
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
        self._logs: list = []
        self._agents = 0
        # The agent processes, in start order (the fleet workers e2e reads a
        # process id and stops an agent for a while).
        self.agent_procs: list[subprocess.Popen] = []
        # The database of the stack, from `__enter__` on.
        self.database: RunDatabase
        self._own_database = None

    # -- lifecycle ---------------------------------------------------------

    def __enter__(self):
        build_binaries()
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
        _assert_ports_free(*self.ports)
        print(f"{self.name} home: {self.home}")

        env = os.environ.copy()
        env["CLOACINA_DEFAULT_EXECUTOR"] = "fleet"
        env.update(self.server_env)
        self._server_argv = [
            f"{BIN_DIR}/cloacina-server",
            "--home", str(self.home),
            "--database-url", self.database.url,
            "--bind", self.server_bind,
            "--bootstrap-key", self.bootstrap_key,
            "--verbose",
        ]
        self._server_env = env
        self._server_starts = 1
        server = self._spawn("server.log", self._server_argv, env)
        self._server = server
        _wait_http(f"{self.server_url}/health", "server", proc=server)
        print("  ok: server up, default executor = fleet")

        shared_target = REPO_ROOT / "target" / "compiler-e2e-cache"
        shared_target.mkdir(parents=True, exist_ok=True)
        # The packages build online (the fixtures carry no vendor folder),
        # with the profile of the binaries.
        cargo_flags = ["build", *CARGO_PROFILE_ARGS, "--lib"]
        compiler = self._spawn(
            "compiler.log",
            [
                f"{BIN_DIR}/cloacina-compiler",
                "--home", str(self.home),
                "--database-url", self.database.url,
                "--bind", self.compiler_bind,
                "--poll-interval-ms", "500",
                "--cargo-target-dir", str(shared_target),
                # A bundled provider has crates.io version deps: it builds
                # against the crates of this checkout.
                "--dev-workspace", str(REPO_ROOT),
                *[f"--cargo-flags-replace={flag}" for flag in cargo_flags],
                "--verbose",
            ],
            None,
        )
        _wait_http(f"{self.compiler_url}/health", "compiler", timeout_s=60.0, proc=compiler)
        print("  ok: compiler up")

        _cloacinactl(
            self.home,
            "config", "profile", "set", "local", self.server_url,
            "--api-key", self.bootstrap_key,
            "--default",
        )
        _cloacinactl(self.home, "config", "set", "compiler.local_addr", self.compiler_bind)

    def __exit__(self, exc_type, exc, tb):
        if exc_type is not None:
            for name in ("server.log", "compiler.log"):
                self.dump(name)
            for i in range(self._agents):
                self.dump(f"agent-{i + 1}.log")
        for proc in reversed(self._procs):
            _kill(proc)
        if self._own_database is not None:
            self._own_database.__exit__(None, None, None)
        return False

    def restart_server(self) -> None:
        """Kill the server (SIGKILL, no drain) and start it again with the
        same arguments. The new server writes `server-<n>.log`."""
        self._server.kill()
        self._server.wait(timeout=10)
        self._server_starts += 1
        self._server = self._spawn(
            f"server-{self._server_starts}.log", self._server_argv, self._server_env
        )
        _wait_http(f"{self.server_url}/health", "server", proc=self._server)

    def _spawn(self, log_name: str, argv: list[str], env) -> subprocess.Popen:
        log = open(self.home / log_name, "w")  # noqa: SIM115 - stays open for the subprocess
        self._logs.append(log)
        proc = subprocess.Popen(argv, cwd=REPO_ROOT, stdout=log, stderr=subprocess.STDOUT, env=env)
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
            fixture_dir = _stage_fixture(self.home, fixture)
            if replace:
                manifest = fixture_dir / "package.toml"
                text = manifest.read_text()
                for old, new in replace.items():
                    assert old in text, f"{fixture}/package.toml has no {old!r}"
                    text = text.replace(old, new)
                manifest.write_text(text)
        else:
            assert not replace, "replace is for a staged Rust fixture"
            fixture_dir = FIXTURES / fixture
        print("  compiling fixture (first run: ~5-10 min cold build; cached: <30s)")
        pkg_id = _upload(self.home, fixture_dir)
        body = _poll_build_status(self.home, pkg_id, {"success", "failed"}, timeout_s=timeout_s)
        assert body.get("build_status") == "success", body
        print("  ok: workflow compiled")
        return body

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
                f"{BIN_DIR}/cloacina-agent",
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
        req = urllib.request.Request(
            f"{self.server_url}{path}",
            data=json.dumps(body).encode() if body is not None else None,
            headers={
                "Authorization": f"Bearer {self.bootstrap_key}",
                "Content-Type": "application/json",
            },
            method=method,
        )
        with urllib.request.urlopen(req, timeout=10) as resp:
            return json.loads(resp.read())

    def tasks(self, execution_id: str, tenant: str = "public") -> list[dict]:
        return self.api("GET", f"/v1/tenants/{tenant}/executions/{execution_id}/tasks")["tasks"]

    # -- logs --------------------------------------------------------------

    def log_text(self, name: str) -> str:
        """The text of a log, with the terminal colour codes removed."""
        for log in self._logs:
            log.flush()
        return _ANSI.sub("", (self.home / name).read_text())

    def dump(self, name: str) -> None:
        try:
            print(f"--- {name} (tail) ---\n{self.log_text(name)[-6000:]}\n--- end {name} ---")
        except Exception as exc:
            print(f"(failed to read {name}: {exc})")
