"""End-to-end test of the compose files of `deploy/docker-compose`
(CLOACINA-T-1605).

The test starts `cloacina.yml` as the docs page "Run Cloacina with Docker
Compose" shows it, and builds and runs a scaffolded Rust package and a
scaffolded Python package. Then it adds `cloacina-agent.yml`, and runs a
workflow with a provider member on the agent. It fails when a run does not
complete.

The page and the files cannot drift apart: the page must hold the text of the
two files, and each command of the test must be a line of the page. The test
changes only what a shared machine needs: the compose project name, the host
ports and the home of `cloacinactl`.
"""

import json
import os
import re
import shlex
import subprocess
import tempfile
import textwrap
import time
from pathlib import Path

import angreal  # type: ignore

from harness.binaries import binary, build_binaries
from harness.cargo import with_core_pins
from harness.output import flush_each_line, print_final_success, print_section_header
from harness.paths import REPO_ROOT
from harness.processes import require_free_ports
from harness.tutorial_pages import bash_commands
from harness.waits import require_http

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

PAGE = REPO_ROOT / "docs/src/content/docs/how-to/service/run-with-docker-compose.md"
BASE_FILE = "deploy/docker-compose/cloacina.yml"
AGENT_FILE = "deploy/docker-compose/cloacina-agent.yml"

# The address and the context file of the page.
PAGE_SERVER = "127.0.0.1:8080"
PAGE_CONTEXT = "/tmp/context.json"

UP = f"docker compose -f {BASE_FILE} up -d"
UP_WITH_AGENT = f"docker compose -f {BASE_FILE} -f {AGENT_FILE} up -d"
READ_KEY = (
    f"docker compose -f {BASE_FILE} exec -T cloacina-server "
    "cat /home/cloacina/.cloacina/bootstrap-key"
)
MAKE_AGENT_KEY = "cloacinactl -o json key create compose-agent --role agent"

IMAGE = re.compile(r"image:\s*(ghcr\.io/colliery-io/cloacina-[a-z]+):(\S+)")


def _page_block(language: str, marker: str) -> str:
    """The code block of the page with this language that holds `marker`."""
    blocks = re.findall(
        rf"^( *)```{language}[^\n]*\n(.*?)^\1```", PAGE.read_text(), flags=re.DOTALL | re.MULTILINE
    )
    found = [textwrap.dedent(body) for _, body in blocks if marker in body]
    assert len(found) == 1, f"the page must have one {language} block with `{marker}`"
    return found[0]


def _files_on_page():
    """The page must hold the text of the two compose files."""
    text = PAGE.read_text()
    for rel in (BASE_FILE, AGENT_FILE):
        block = f'```yaml title="{rel}"\n{(REPO_ROOT / rel).read_text()}```\n'
        assert block in text, (
            f"the page does not show {rel} as it is in the repository.\n"
            f"Change the page with the file: {PAGE}"
        )


def _pull_images():
    """Get the images of the two files. Returns the tags that this run made.

    Between a version bump and its release, the files name a version that has
    no images yet. The test then runs the files with the images of the last
    release (`latest`) under the tag of the new version, and says so.
    """
    made = []
    text = (REPO_ROOT / BASE_FILE).read_text() + (REPO_ROOT / AGENT_FILE).read_text()
    for name, tag in sorted(set(IMAGE.findall(text))):
        image = f"{name}:{tag}"
        if subprocess.run(["docker", "image", "inspect", image], capture_output=True, check=False).returncode == 0:
            continue
        if subprocess.run(["docker", "pull", "-q", image], capture_output=True, check=False).returncode == 0:
            continue
        print(
            f"  WARNING: {image} is not published. This run uses {name}:latest, "
            "the image of the last release, in its place."
        )
        subprocess.run(["docker", "pull", "-q", f"{name}:latest"], check=True)
        subprocess.run(["docker", "tag", f"{name}:latest", image], check=True)
        made.append(image)
    return made


def _release_of_compiler_image() -> str:
    """The release of the compiler image that this run uses."""
    name, tag = next(
        found for found in IMAGE.findall((REPO_ROOT / BASE_FILE).read_text())
        if found[0].endswith("-compiler")
    )
    out = subprocess.run(
        ["docker", "run", "--rm", f"{name}:{tag}", "--version"],
        capture_output=True, text=True, check=True,
    ).stdout
    return out.split()[-1]


class _Page:
    """Runs commands of the page with the project, the ports and the home of
    this run."""

    def __init__(self, home: Path, cloacinactl: Path, project: str, port: int, compiler_port: int):
        self.home = home
        self.cloacinactl = cloacinactl
        self.server = f"127.0.0.1:{port}"
        self.commands = bash_commands(PAGE).splitlines()
        self.vars = {}
        self.env = os.environ.copy()
        self.env.update(
            COMPOSE_PROJECT_NAME=project,
            CLOACINA_PORT=str(port),
            CLOACINA_COMPILER_PORT=str(compiler_port),
        )
        self.env.pop("CLOACINA_AGENT_KEY", None)

    def _argv(self, command: str, on_page: str | None = None) -> list[str]:
        on_page = on_page or command
        if not any(on_page in line for line in self.commands):
            raise AssertionError(
                f"the page has no command `{on_page}`.\nChange this test with the page: {PAGE}"
            )
        text = command.replace(PAGE_SERVER, self.server)
        text = text.replace(PAGE_CONTEXT, str(self.home / "context.json"))
        for name, value in self.vars.items():
            text = text.replace(name, shlex.quote(value))
        words = shlex.split(text)
        if words[0] == "cloacinactl":
            return [str(self.cloacinactl), "--home", str(self.home), *words[1:]]
        assert words[:2] == ["docker", "compose"], command
        return words

    def run(self, command: str, on_page: str | None = None) -> str:
        """Run one command of the page to its end. Returns its stdout.

        `on_page`: the text of the page, when it differs from `command` by a
        placeholder such as `<execution_id>`.
        """
        argv = self._argv(command, on_page)
        cwd = self.home if argv[0] == str(self.cloacinactl) else REPO_ROOT
        proc = subprocess.run(argv, cwd=cwd, capture_output=True, text=True, env=self.env, check=False)
        if proc.returncode != 0:
            raise AssertionError(
                f"`{command}` exited {proc.returncode}\n"
                f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
            )
        return proc.stdout

    def upload_and_load(self, package: str, workflow: str, timeout_s: float):
        """Pack and upload a package, and wait until its workflow is loaded."""
        self.run(f"cloacinactl package pack {package}")
        out = self.run(f"cloacinactl package upload {package}-0.1.0.cloacina")
        package_id = out.strip().splitlines()[-1].split()[0]
        deadline = time.time() + timeout_s
        inspect = ""
        while time.time() < deadline:
            if workflow in self.run("cloacinactl workflow list"):
                print(f"  ok: package {package} built, workflow {workflow} loaded")
                return
            inspect = self.run(
                f"cloacinactl package inspect {package_id}",
                on_page="cloacinactl package inspect <package_id>",
            )
            if "Build status: failed" in inspect:
                raise AssertionError(f"the build of {package} failed:\n{inspect}")
            time.sleep(3.0)
        raise AssertionError(
            f"the workflow `{workflow}` did not load in {timeout_s:.0f} s:\n{inspect}"
        )

    def run_to_completed(self, workflow: str) -> str:
        """Run a workflow, and wait for `Completed`. Returns the execution ID."""
        out = self.run(f"cloacinactl workflow run {workflow} --context {PAGE_CONTEXT}")
        execution_id = out.strip().splitlines()[-1].split()[0]
        deadline = time.time() + 180.0
        status = ""
        while time.time() < deadline:
            status = self.run(
                f"cloacinactl execution status {execution_id}",
                on_page="cloacinactl execution status <execution_id>",
            )
            if "Completed" in status or "Failed" in status:
                break
            time.sleep(1.0)
        assert "Completed" in status, f"the run of {workflow} did not complete:\n{status}"
        print(f"  ok: workflow {workflow} ran to Completed ({execution_id})")
        return execution_id


def _down(page: _Page):
    subprocess.run(
        ["docker", "compose", "-f", BASE_FILE, "-f", AGENT_FILE, "down", "-v", "--remove-orphans"],
        cwd=REPO_ROOT,
        env=page.env,
        capture_output=True,
        check=False,
    )


@test()
@e2e()
@angreal.command(
    name="compose",
    about="start the compose files of deploy/docker-compose as the docs show them, and run packages on them",
    when_to_use=[
        "after a change to deploy/docker-compose or to the Docker Compose page",
        "checking that a package builds and runs on the release images",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
@angreal.argument(
    name="cloacinactl",
    long="cloacinactl",
    help="Use this cloacinactl binary. Without it, the task builds the one of the checkout.",
    takes_value=True,
    required=False,
)
def compose(cloacinactl=None):
    """The compose project is `COMPOSE_PROJECT_NAME` (default
    `cloacina-compose-e2e`), and the host ports are `CLOACINA_PORT` (18098)
    and `CLOACINA_COMPILER_PORT` (19018). The task removes the containers and
    the volumes of the project before and after the run."""
    flush_each_line()
    print_section_header("compose e2e")
    _files_on_page()
    print("  ok: the page shows the two compose files")

    if cloacinactl is None:
        build_binaries("cloacinactl")
        cloacinactl = binary("cloacinactl")

    project = os.environ.get("COMPOSE_PROJECT_NAME", "cloacina-compose-e2e")
    port = int(os.environ.get("CLOACINA_PORT", "18098"))
    compiler_port = int(os.environ.get("CLOACINA_COMPILER_PORT", "19018"))
    home = Path(tempfile.mkdtemp(prefix="compose-e2e-"))
    print(f"compose-e2e home: {home}")
    page = _Page(home, Path(cloacinactl).resolve(), project, port, compiler_port)
    health = f"http://{page.server}/health"

    _down(page)
    require_free_ports(port, compiler_port)
    made_tags = _pull_images()
    try:
        # The default stack.
        page.run(UP)
        require_http(health, "server", timeout_s=120.0)
        assert f"ADMIN_KEY=$({READ_KEY})" in page.commands, "the bootstrap key step changed"
        page.vars['"$ADMIN_KEY"'] = page.run(READ_KEY).strip()
        page.run(f'cloacinactl config profile set compose http://{PAGE_SERVER} --api-key "$ADMIN_KEY"')
        page.run("cloacinactl config profile use compose")
        print("  ok: default stack up, profile set")

        assert f"""echo '{{"input": "hello"}}' > {PAGE_CONTEXT}""" in page.commands
        (home / "context.json").write_text('{"input": "hello"}')

        # A Rust build fetches and compiles the dependencies of the package.
        page.run("cloacinactl package new hello-rust --lang rust")
        if made_tags:
            # The crates of the new version are not on crates.io before its
            # release either: the package gets those of the release of the images.
            release = _release_of_compiler_image()
            print(f"  WARNING: hello-rust uses the crates of {release}, the release of the images")
            manifest = home / "hello-rust/Cargo.toml"
            manifest.write_text(with_core_pins(manifest.read_text(), release))
        page.upload_and_load("hello-rust", "hello_rust", timeout_s=900.0)
        page.run_to_completed("hello_rust")

        page.run("cloacinactl package new hello-python")
        page.upload_and_load("hello-python", "hello_python", timeout_s=180.0)
        page.run_to_completed("hello_python")

        # The stack with an agent.
        assert (
            f"export CLOACINA_AGENT_KEY=$({MAKE_AGENT_KEY} | jq -r '.key')" in page.commands
        ), "the agent key step changed"
        page.env["CLOACINA_AGENT_KEY"] = json.loads(page.run(MAKE_AGENT_KEY))["key"]
        page.run(UP_WITH_AGENT)
        require_http(health, "server", timeout_s=120.0)
        print("  ok: stack with an agent up")
        page.run_to_completed("hello_python")

        # A workflow with a provider member, on the agent.
        page.run("cloacinactl package new read-hostname")
        package = home / "read-hostname"
        with open(package / "package.toml", "a") as manifest:
            manifest.write("\n" + _page_block("toml", "[metadata.providers]"))
        (package / "workflow/read_hostname/tasks.py").write_text(
            _page_block("python", "cloaca.constructor(")
        )
        page.upload_and_load("read-hostname", "read_hostname", timeout_s=900.0)
        execution_id = page.run_to_completed("read_hostname")
        context = page.run(
            f"cloacinactl execution context {execution_id}",
            on_page="cloacinactl execution context <execution_id>",
        )
        hostname = subprocess.run(
            ["docker", "compose", "-f", BASE_FILE, "-f", AGENT_FILE,
             "exec", "-T", "cloacina-agent", "cat", "/etc/hostname"],
            cwd=REPO_ROOT, env=page.env, capture_output=True, text=True, check=True,
        ).stdout.strip()
        assert f'"hostname": "{hostname}"' in context, (
            f"the provider did not read the host name of the agent ({hostname}):\n{context}"
        )
        print("  ok: the provider member ran on the agent")

        print_final_success("compose e2e")
    except BaseException:
        logs = subprocess.run(
            ["docker", "compose", "-f", BASE_FILE, "-f", AGENT_FILE,
             "logs", "--no-color", "--tail", "60",
             "cloacina-server", "cloacina-compiler", "cloacina-agent"],
            cwd=REPO_ROOT, env=page.env, capture_output=True, text=True, check=False,
        )
        print("\n---- last 60 log lines of each service ----")
        print(logs.stdout)
        raise
    finally:
        _down(page)
        for image in made_tags:
            subprocess.run(["docker", "rmi", image], capture_output=True, check=False)
