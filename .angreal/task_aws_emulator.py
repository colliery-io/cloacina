"""
AWS Emulator for the AWS provider tests (CLOACINA-T-1338, COLLIERY-I-0697).

`angreal aws-emulator up` builds the pinned emulator image
(providers/aws-emulator/Dockerfile) and starts it as the compose project
`cloacina-aws-emulator`. It refuses to start when another project uses its
port, container name, network or a volume. It waits until S3, Glue, Athena
and STS answer.

`angreal aws-emulator down` stops the emulator and removes its container and
network. It touches nothing else.

`angreal aws-emulator env` prints the variables that point a test at the
emulator. `angreal aws-emulator smoke` runs the smoke test against it.

This group is separate from `angreal services`: those commands do not touch
the emulator, and these commands do not touch the backing services.
"""

import json
import os
import socket
import ssl
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

import angreal  # type: ignore

PROJECT_ROOT = Path(angreal.get_root()).parent
AWS_EMULATOR_DIR = PROJECT_ROOT / "providers" / "aws-emulator"
AWS_EMULATOR_COMPOSE_FILE = AWS_EMULATOR_DIR / "compose.yaml"
AWS_EMULATOR_SMOKE_MANIFEST = AWS_EMULATOR_DIR / "smoke" / "Cargo.toml"

# The one place that sets the emulator's port. It must differ from every port
# that a live or dev stack on the same Docker host publishes.
AWS_EMULATOR_PORT = 9297
AWS_EMULATOR_PROJECT = "cloacina-aws-emulator"
AWS_EMULATOR_CONTAINER = "cloacina-aws-emulator"
AWS_EMULATOR_NETWORK = "cloacina-aws-emulator"
# The tag that compose.yaml gives the image it builds.
AWS_EMULATOR_IMAGE = "cloacina-aws-emulator:local"
# The host folder that receives the emulator's files (ca.pem, config).
AWS_EMULATOR_HOME = PROJECT_ROOT / "target" / "aws-emulator"
AWS_EMULATOR_REGION = "us-east-1"
# Fixed test credentials. The emulator runs with `--auth off`.
AWS_EMULATOR_ACCESS_KEY = "cloacina-test"
AWS_EMULATOR_SECRET_KEY = "cloacina-test-secret"

AWS_EMULATOR_READY_TIMEOUT = 120

aws_emulator = angreal.command_group(
    name="aws-emulator", about="AWS Emulator for the AWS provider tests"
)


def _awsemu_endpoint() -> str:
    # 127.0.0.1, not localhost: the SDK then puts the S3 bucket in the path.
    return f"https://127.0.0.1:{AWS_EMULATOR_PORT}"


def _awsemu_ca_file() -> Path:
    return AWS_EMULATOR_HOME / str(AWS_EMULATOR_PORT) / "ca.pem"


def _awsemu_test_env() -> dict:
    """The variables that point an AWS SDK at the emulator."""
    return {
        "AWS_ENDPOINT_URL": _awsemu_endpoint(),
        "AWS_ACCESS_KEY_ID": AWS_EMULATOR_ACCESS_KEY,
        "AWS_SECRET_ACCESS_KEY": AWS_EMULATOR_SECRET_KEY,
        "AWS_REGION": AWS_EMULATOR_REGION,
        "AWS_DEFAULT_REGION": AWS_EMULATOR_REGION,
        "AWS_EC2_METADATA_DISABLED": "true",
        "AWS_DISABLE_HOST_PREFIX_INJECTION": "true",
        # The AWS SDK for Rust reads the CA certificate from SSL_CERT_FILE.
        "SSL_CERT_FILE": str(_awsemu_ca_file()),
    }


def _awsemu_compose_env() -> dict:
    env = dict(os.environ)
    env["CLOACINA_AWS_EMULATOR_PORT"] = str(AWS_EMULATOR_PORT)
    env["CLOACINA_AWS_EMULATOR_HOME"] = str(AWS_EMULATOR_HOME)
    env["CLOACINA_AWS_EMULATOR_USER"] = f"{os.getuid()}:{os.getgid()}"
    return env


def _awsemu_compose(*args, capture=False) -> subprocess.CompletedProcess:
    cmd = ["docker", "compose", "-p", AWS_EMULATOR_PROJECT, "-f", str(AWS_EMULATOR_COMPOSE_FILE), *args]
    return subprocess.run(cmd, env=_awsemu_compose_env(), capture_output=capture, text=True, check=False)


def _awsemu_docker_json(*args):
    out = subprocess.run(["docker", *args], capture_output=True, text=True, check=False)
    if out.returncode != 0:
        return None
    return json.loads(out.stdout)


def _awsemu_project_of(labels) -> str:
    return (labels or {}).get("com.docker.compose.project", "")


def _awsemu_ours(container) -> bool:
    """True for a container that compose made for this project.

    The image carries the compose labels of its build, so a container that
    someone else runs from it has the project label too. Only compose sets
    `config-hash` on the containers it makes.
    """
    labels = container["Config"].get("Labels") or {}
    return (
        _awsemu_project_of(labels) == AWS_EMULATOR_PROJECT
        and "com.docker.compose.config-hash" in labels
    )


def _awsemu_port_in_use(port: int) -> bool:
    for host in ("127.0.0.1", "0.0.0.0"):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            try:
                s.bind((host, port))
            except OSError:
                return True
    return False


def _awsemu_emulator_running() -> bool:
    data = _awsemu_docker_json("container", "inspect", AWS_EMULATOR_CONTAINER)
    if not data:
        return False
    c = data[0]
    return c["State"]["Running"] and _awsemu_ours(c)


def awsemu_preflight() -> list:
    """Problems that must stop a start. An empty list means safe to start.

    The Docker host can also run live stacks. The emulator must not take a
    port, a container name, a network or a volume of another project.
    """
    problems = []

    ids = subprocess.run(["docker", "ps", "-aq"], capture_output=True, text=True, check=False)
    if ids.returncode != 0:
        return ["docker is not reachable: " + ids.stderr.strip()]
    containers = _awsemu_docker_json("container", "inspect", *ids.stdout.split()) if ids.stdout.strip() else []

    config = _awsemu_compose("config", "--format", "json", capture=True)
    if config.returncode != 0:
        return ["docker compose config failed: " + config.stderr.strip()]
    named_volumes = {
        v.get("name") or key for key, v in (json.loads(config.stdout).get("volumes") or {}).items()
    }
    home = str(AWS_EMULATOR_HOME.resolve())

    ours_running = False
    for c in containers or []:
        name = c["Name"].lstrip("/")
        project = _awsemu_project_of(c["Config"]["Labels"])
        ours = _awsemu_ours(c)
        if name == AWS_EMULATOR_CONTAINER and not ours:
            problems.append(f"container name {name} is taken by a container that this compose project did not make")
        if ours:
            ours_running = ours_running or c["State"]["Running"]
            continue
        for bindings in (c["HostConfig"].get("PortBindings") or {}).values():
            for b in bindings or []:
                if b.get("HostPort") == str(AWS_EMULATOR_PORT):
                    problems.append(
                        f"port {AWS_EMULATOR_PORT} is published by container {name} "
                        f"(project '{project or 'none'}')"
                    )
        for m in c.get("Mounts") or []:
            if m.get("Type") == "volume" and m.get("Name") in named_volumes:
                problems.append(f"volume {m['Name']} is used by container {name}")
            if m.get("Type") == "bind" and m.get("Source") == home:
                problems.append(f"folder {home} is mounted by container {name}")

    for vol in sorted(named_volumes):
        data = _awsemu_docker_json("volume", "inspect", vol)
        if data and _awsemu_project_of(data[0].get("Labels")) != AWS_EMULATOR_PROJECT:
            problems.append(f"volume {vol} belongs to project '{_awsemu_project_of(data[0].get('Labels')) or 'none'}'")

    net = _awsemu_docker_json("network", "inspect", AWS_EMULATOR_NETWORK)
    if net and _awsemu_project_of(net[0].get("Labels")) != AWS_EMULATOR_PROJECT:
        problems.append(f"network {AWS_EMULATOR_NETWORK} belongs to project '{_awsemu_project_of(net[0].get('Labels')) or 'none'}'")

    if not ours_running and _awsemu_port_in_use(AWS_EMULATOR_PORT):
        problems.append(f"port {AWS_EMULATOR_PORT} is in use on this host")
    return problems


def _awsemu_ssl_context() -> ssl.SSLContext:
    return ssl.create_default_context(cafile=str(_awsemu_ca_file()))


def _awsemu_probe(service: str, method: str, path: str, headers: dict, body: bytes) -> int:
    """Send one request for `service` and return the HTTP status.

    Authentication is off, so the signature is not checked; the emulator
    reads the service name from the credential scope.
    """
    day = time.strftime("%Y%m%d", time.gmtime())
    h = {
        "Authorization": (
            f"AWS4-HMAC-SHA256 Credential={AWS_EMULATOR_ACCESS_KEY}/{day}/"
            f"{AWS_EMULATOR_REGION}/{service}/aws4_request, SignedHeaders=host, Signature=0"
        ),
        "X-Amz-Date": time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()),
        **headers,
    }
    req = urllib.request.Request(_awsemu_endpoint() + path, data=body or None, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, context=_awsemu_ssl_context(), timeout=5) as r:
            return r.status
    except urllib.error.HTTPError as e:
        return e.code


AWSEMU_PROBES = {
    "S3": ("s3", "GET", "/", {}, b""),
    "Glue": (
        "glue", "POST", "/",
        {"X-Amz-Target": "AWSGlue.GetDatabases", "Content-Type": "application/x-amz-json-1.1"},
        b"{}",
    ),
    "Athena": (
        "athena", "POST", "/",
        {"X-Amz-Target": "AmazonAthena.ListWorkGroups", "Content-Type": "application/x-amz-json-1.1"},
        b"{}",
    ),
    "STS": (
        "sts", "POST", "/",
        {"Content-Type": "application/x-www-form-urlencoded"},
        b"Action=GetCallerIdentity&Version=2011-06-15",
    ),
}


def awsemu_wait_ready(timeout: int = AWS_EMULATOR_READY_TIMEOUT) -> bool:
    """Wait for the health route, then for S3, Glue, Athena and STS."""
    deadline = time.monotonic() + timeout
    pending = dict(AWSEMU_PROBES)
    healthy = False
    while time.monotonic() < deadline:
        if not _awsemu_emulator_running():
            print("The emulator container stopped. Its log:", file=sys.stderr)
            _awsemu_compose("logs", "--tail", "50")
            return False
        try:
            if not healthy and _awsemu_ca_file().exists():
                with urllib.request.urlopen(
                    _awsemu_endpoint() + "/__admin/health", context=_awsemu_ssl_context(), timeout=5
                ) as r:
                    healthy = r.status == 200
            if healthy:
                for name, probe in list(pending.items()):
                    status = _awsemu_probe(*probe)
                    if status == 200:
                        print(f"  {name}: answers")
                        del pending[name]
                if not pending:
                    return True
        except (OSError, ssl.SSLError, urllib.error.URLError):
            pass
        time.sleep(1)
    print(f"Not ready after {timeout} s: health={healthy}, waiting for {sorted(pending)}", file=sys.stderr)
    return False


def _awsemu_print_env():
    for key, value in _awsemu_test_env().items():
        print(f"export {key}={value}")


@aws_emulator()
@angreal.command(
    name="up",
    about="build and start the pinned AWS Emulator; wait for S3, Glue, Athena and STS",
    when_to_use=["running AWS provider tests", "running an AWS provider certify harness"],
    when_not_to_use=["tests that do not call AWS"],
    tool=angreal.ToolDescription(
        "Builds providers/aws-emulator/Dockerfile and starts the compose project "
        "cloacina-aws-emulator on 127.0.0.1:9297. Refuses to start when another project "
        "uses its port, container name, network or a volume. Touches no other container.",
        risk_level="safe",
    ),
)
def aws_emulator_up():
    problems = awsemu_preflight()
    if problems:
        print("Refusing to start the AWS Emulator:", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        return 1
    AWS_EMULATOR_HOME.mkdir(parents=True, exist_ok=True)
    # CLOACINA-T-1374: in CI the step `.github/actions/ci-image` pulls the
    # prebuilt image and tags it `cloacina-aws-emulator:local`. It sets this
    # variable, and compose then starts that image and builds nothing. The
    # image comes from the same Dockerfile. Without the variable the task
    # builds, as on a development machine.
    build_flag = "--build"
    if os.environ.get("CLOACINA_AWS_EMULATOR_PREBUILT") == "1":
        if _awsemu_docker_json("image", "inspect", AWS_EMULATOR_IMAGE) is None:
            print(
                f"CLOACINA_AWS_EMULATOR_PREBUILT=1, but there is no image {AWS_EMULATOR_IMAGE}",
                file=sys.stderr,
            )
            return 1
        print(f"Prebuilt image {AWS_EMULATOR_IMAGE} (no docker build)", flush=True)
        build_flag = "--no-build"
    if _awsemu_compose("up", "-d", build_flag).returncode != 0:
        print("docker compose up failed", file=sys.stderr)
        return 1
    print(f"Waiting for the AWS Emulator at {_awsemu_endpoint()} ...")
    if not awsemu_wait_ready():
        return 1
    print("The AWS Emulator is ready. To point a test at it:")
    _awsemu_print_env()
    return 0


@aws_emulator()
@angreal.command(
    name="down",
    about="stop the AWS Emulator and remove its container and network",
    when_to_use=["after AWS provider tests"],
    when_not_to_use=["stopping the backing services (use angreal services down)"],
    tool=angreal.ToolDescription(
        "Runs docker compose down for the project cloacina-aws-emulator only. "
        "The emulator keeps its state in memory, so its resources are lost.",
        risk_level="safe",
    ),
)
def aws_emulator_down():
    return _awsemu_compose("down").returncode


@aws_emulator()
@angreal.command(name="env", about="print the variables that point a test at the AWS Emulator")
def aws_emulator_env():
    _awsemu_print_env()
    return 0


@aws_emulator()
@angreal.command(
    name="smoke",
    about="run the AWS SDK smoke test against the AWS Emulator",
    when_to_use=["after angreal aws-emulator up", "checking a new emulator pin"],
)
def aws_emulator_smoke():
    run_env = dict(os.environ)
    for key in ("AWS_SESSION_TOKEN", "AWS_PROFILE"):
        run_env.pop(key, None)
    run_env.update(_awsemu_test_env())
    return subprocess.run(
        ["cargo", "run", "--manifest-path", str(AWS_EMULATOR_SMOKE_MANIFEST)],
        cwd=PROJECT_ROOT, env=run_env, check=False,
    ).returncode
