"""End-to-end test of service tutorial 01, "Deploy a Server" (CLOACINA-T-1604).

The test runs the commands of the tutorial page, in the order of the page:
start the server, get the bootstrap key, create the tenant, start the compiler
of the tenant, make a tenant key and a profile, upload the scaffolded package,
run the workflow, and read the events, the context and the origin of the run
(CLOACINA-T-1612). It fails when the package does not load.

Each command is a line of the page. `_step` refuses a command that the page
does not hold, so a change of the page that the test does not follow fails the
test. The test changes only what a shared machine needs: its own home, its own
ports and its own database URL.
"""

import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

import angreal  # type: ignore

from .._utils import print_final_success, print_section_header
from .compiler import BIN_DIR, _assert_ports_free, _build_binaries, _kill, _wait_http

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

REPO_ROOT = Path(__file__).resolve().parents[3]
TUTORIAL = (
    REPO_ROOT / "docs/src/content/docs/tutorials/service/01-deploy-a-server.md"
)
# Step 1 of the page makes a database for the server. The test makes its own
# in the Postgres of .angreal/docker-compose.yaml: a database that a server
# used before has an admin key, and the server then writes no bootstrap key.
COMPOSE_DATABASE = "service_tutorial_e2e"
COMPOSE_DATABASE_URL = f"postgres://cloacina:cloacina@localhost:15432/{COMPOSE_DATABASE}"

# The addresses of the page, and the ones the test uses in their place.
PAGE_SERVER = "127.0.0.1:8080"
SERVER_BIND = "127.0.0.1:18096"
COMPILER_BIND = "127.0.0.1:19016"


def _page_commands(page: Path = TUTORIAL) -> str:
    """The text of the bash blocks of the page, each command on one line."""
    blocks = re.findall(r"```bash\n(.*?)```", page.read_text(), flags=re.DOTALL)
    text = "\n".join(blocks).replace("\\\n", " ")
    return "\n".join(" ".join(line.split()) for line in text.splitlines())


class _Tutorial:
    """Runs commands of the page with the home, the ports and the variables
    of this run."""

    def __init__(self, home: Path, database_url: str):
        self.home = home
        self.commands = _page_commands().splitlines()
        self.vars = {"DATABASE_URL": database_url}
        self.env = os.environ.copy()
        # `server start` and `compiler start` run the binaries from PATH.
        self.env["PATH"] = f"{REPO_ROOT / BIN_DIR}{os.pathsep}{self.env['PATH']}"

    def argv(self, command: str, extra: tuple[str, ...] = ()) -> list[str]:
        """The arguments of one command of the page. `extra` goes at the end."""
        if command not in self.commands:
            raise AssertionError(
                f"the tutorial page has no command `{command}`.\n"
                f"Change this test with the page: {TUTORIAL}"
            )
        text = command.replace(PAGE_SERVER, SERVER_BIND)
        for name, value in self.vars.items():
            text = text.replace(f'"${name}"', shlex.quote(value))
        words = shlex.split(text)
        assert words[0] == "cloacinactl", command
        return [
            str(REPO_ROOT / BIN_DIR / "cloacinactl"),
            "--home", str(self.home),
            *words[1:],
            *extra,
        ]

    def run(self, command: str, check: bool = True) -> str:
        """Run one command of the page to its end. Returns its stdout."""
        proc = subprocess.run(
            self.argv(command),
            cwd=self.home,
            capture_output=True,
            text=True,
            env=self.env,
            check=False,
        )
        if check and proc.returncode != 0:
            raise AssertionError(
                f"`{command}` exited {proc.returncode}\n"
                f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
            )
        return proc.stdout

    def start(self, command: str, log: str, extra: tuple[str, ...] = ()):
        """Start one long-running command of the page."""
        out = open(self.home / log, "w")  # noqa: SIM115 - stays open for the subprocess
        return subprocess.Popen(
            self.argv(command, extra),
            cwd=self.home,
            stdout=out,
            stderr=subprocess.STDOUT,
            env=self.env,
        )


def _tenant_key(admin_key: str) -> str:
    """Step 6 of the page: `POST /v1/tenants/acme/keys` with the admin key."""
    page = TUTORIAL.read_text()
    assert f"http://{PAGE_SERVER}/v1/tenants/acme/keys" in page, "step 6 changed"
    body = '{"name": "acme-tutorial", "role": "write"}'
    assert body in page, "step 6 changed"
    req = urllib.request.Request(
        f"http://{SERVER_BIND}/v1/tenants/acme/keys",
        data=body.encode(),
        headers={
            "Authorization": f"Bearer {admin_key}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10.0) as resp:
        return json.loads(resp.read().decode())["key"]


def _make_compose_database():
    """Start the Postgres of the compose file and make an empty database."""
    compose = ["docker", "compose", "-f", ".angreal/docker-compose.yaml"]
    subprocess.run([*compose, "up", "-d", "postgres"], cwd=REPO_ROOT, check=True)
    from .._utils import wait_for_postgres_stable

    wait_for_postgres_stable(cwd=REPO_ROOT)
    for sql in (
        f"DROP DATABASE IF EXISTS {COMPOSE_DATABASE} WITH (FORCE);",
        f"CREATE DATABASE {COMPOSE_DATABASE};",
    ):
        subprocess.run(
            [*compose, "exec", "-T", "postgres",
             "psql", "-U", "cloacina", "-d", "postgres", "-c", sql],
            cwd=REPO_ROOT,
            check=True,
        )


@test()
@e2e()
@angreal.command(
    name="service-tutorial",
    about="run the commands of service tutorial 01 against a live server and compiler",
    when_to_use=[
        "after a change to service tutorial 01",
        "checking that a package of a named tenant builds and loads",
    ],
    when_not_to_use=["unit testing", "running without docker or a Postgres URL"],
)
@angreal.argument(
    name="database_url",
    long="database-url",
    help=(
        "Use this database in place of a new one in the Postgres of "
        ".angreal/docker-compose.yaml. It must be a database that no server "
        "has used, and the role of the URL must be able to create roles and "
        "schemas."
    ),
    takes_value=True,
    required=False,
)
def service_tutorial(database_url=None):
    reconfigure = getattr(sys.stdout, "reconfigure", None)
    if reconfigure is not None:
        reconfigure(line_buffering=True)
    print_section_header("service tutorial 01 e2e")
    _build_binaries()
    if database_url is None:
        _make_compose_database()
        database_url = COMPOSE_DATABASE_URL
    _assert_ports_free(18096, 19016)

    home = Path(tempfile.mkdtemp(prefix="service-tutorial-e2e-"))
    print(f"service-tutorial-e2e home: {home}")
    page = _Tutorial(home, database_url)
    server = None
    compiler = None
    tenant_made = False
    try:
        # Step 2: start the server.
        server = page.start(
            'cloacinactl server start --bind 127.0.0.1:8080 --database-url "$DATABASE_URL" --single-trust',
            "server.log",
        )
        _wait_http(f"http://{SERVER_BIND}/health", "server", proc=server)
        print("  ok: step 2, server up")

        # Step 3: the bootstrap admin key. The page reads
        # `~/.cloacina/bootstrap-key`; the home of this run is its own folder.
        assert "ADMIN_KEY=$(cat ~/.cloacina/bootstrap-key)" in page.commands
        page.vars["ADMIN_KEY"] = (home / "bootstrap-key").read_text().strip()
        print("  ok: step 3, bootstrap key read")

        # Step 4: create the tenant.
        page.run(
            'cloacinactl tenant create acme --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"'
        )
        tenant_made = True
        print("  ok: step 4, tenant acme created")

        # Step 5: start the compiler of the tenant. The bind address is not on
        # the page: the default port can be in use on a shared machine.
        compiler = page.start(
            'cloacinactl compiler start --database-url "$DATABASE_URL" --tenant-schema acme',
            "compiler.log",
            extra=("--bind", COMPILER_BIND),
        )
        _wait_http(
            f"http://{COMPILER_BIND}/health", "compiler", timeout_s=60.0, proc=compiler
        )
        print("  ok: step 5, compiler of acme up")

        # Steps 6 and 7: a tenant key and a profile.
        page.vars["ACME_KEY"] = _tenant_key(page.vars["ADMIN_KEY"])
        page.run(
            'cloacinactl config profile set acme-prod http://127.0.0.1:8080 --api-key "$ACME_KEY"'
        )
        page.run("cloacinactl config profile use acme-prod")
        print("  ok: steps 6 and 7, tenant key and profile")

        # Step 8: make, pack and upload the package.
        page.run("cloacinactl package new hello-world")
        page.run("cloacinactl package validate hello-world")
        page.run("cloacinactl package pack hello-world")
        out = page.run(
            "cloacinactl package upload hello-world-0.1.0.cloacina --tenant acme"
        )
        package_id = out.strip().splitlines()[-1].split()[0]
        print(f"  ok: step 8, package uploaded ({package_id})")

        # The workflow must load. This is the fault of CLOACINA-T-1604: with
        # no compiler for `acme`, the package stayed `pending` for ever.
        deadline = time.time() + 180.0
        listed = ""
        while time.time() < deadline:
            listed = page.run("cloacinactl workflow list --tenant acme")
            if "hello_world" in listed:
                break
            time.sleep(2.0)
        else:
            inspect = subprocess.run(
                [
                    str(REPO_ROOT / BIN_DIR / "cloacinactl"), "--home", str(home),
                    "package", "inspect", package_id, "--tenant", "acme",
                ],
                capture_output=True, text=True, check=False,
            )
            raise AssertionError(
                "the workflow `hello_world` did not load in 180 s.\n"
                f"workflow list:\n{listed}\npackage inspect:\n{inspect.stdout}{inspect.stderr}"
            )
        print("  ok: step 8, workflow hello_world loaded")

        # Step 9: run an execution, and wait for its end.
        assert """echo '{"input": "hello"}' > /tmp/context.json""" in page.commands
        (home / "context.json").write_text('{"input": "hello"}')
        run_command = "cloacinactl workflow run hello_world --tenant acme --context /tmp/context.json"
        argv = [
            str(home / "context.json") if word == "/tmp/context.json" else word
            for word in page.argv(run_command)
        ]
        proc = subprocess.run(
            argv, cwd=home, capture_output=True, text=True, env=page.env, check=False
        )
        assert proc.returncode == 0, f"workflow run failed:\n{proc.stdout}{proc.stderr}"
        page.vars["EXEC_ID"] = proc.stdout.strip().splitlines()[-1].split()[0]
        deadline = time.time() + 120.0
        status = ""
        while time.time() < deadline:
            status = page.run('cloacinactl execution status "$EXEC_ID" --tenant acme')
            if "Completed" in status or "Failed" in status:
                break
            time.sleep(1.0)
        assert "Completed" in status, f"the execution did not complete:\n{status}"
        print(f"  ok: step 9, execution {page.vars['EXEC_ID']} completed")

        # Step 9, reading the run (CLOACINA-T-1612). The event table has the
        # event types and the task names in full; before, it cut each cell to
        # the width of its header (`task_comp…`).
        events = page.run('cloacinactl execution events "$EXEC_ID" --tenant acme')
        for text in (
            "EVENT_TYPE",
            "ATTEMPT",
            "task_completed",
            "workflow_completed",
            "acme::hello-world::hello_world::hello",
            "acme::hello-world::hello_world::goodbye",
        ):
            assert text in events, f"the event table has no `{text}`:\n{events}"
        assert "…" not in events, f"the event table cuts a cell:\n{events}"
        context = page.run('cloacinactl execution context "$EXEC_ID" --tenant acme')
        for text in (
            "--- execution (",
            "--- task acme::hello-world::hello_world::hello (",
            '"hello": "world"',
            '"done": true',
        ):
            assert text in context, f"the context has no `{text}`:\n{context}"
        listed = page.run("cloacinactl execution list --tenant acme")
        row = next(
            (line for line in listed.splitlines() if page.vars["EXEC_ID"] in line), ""
        )
        assert "ORIGIN" in listed and "manual" in row, (
            f"the execution list does not show the origin of the run:\n{listed}"
        )
        print("  ok: step 9, events, context and origin read")

        print_final_success("service tutorial 01 e2e")
    except BaseException:
        for label in ("server", "compiler"):
            log = home / f"{label}.log"
            if log.exists():
                print(f"\n---- last 60 lines of {label}.log ----")
                for line in log.read_text(errors="replace").splitlines()[-60:]:
                    print(line)
        raise
    finally:
        # Step 12: remove the tenant, so that a second run can make it again.
        if tenant_made and server is not None and server.poll() is None:
            page.run(
                'cloacinactl tenant delete acme --force --server http://127.0.0.1:8080 --api-key "$ADMIN_KEY"',
                check=False,
            )
        _kill(compiler)
        _kill(server)
