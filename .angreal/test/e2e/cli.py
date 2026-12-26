"""End-to-end CLI tests for cloacinactl.

Builds cloacina-server + cloacinactl, spins the server up against Postgres,
and drives it exclusively through the `cloacinactl` subprocess. Asserts on
stdout / stderr / exit-code so the ADR-0003 contract is regression-tested.

Coverage in v1 is deliberately narrow — one happy path per noun, plus the
three key error-path checks (unreachable server, invalid key, not-found).
Broader matrix coverage is follow-up work once the server-side routes under
test are stable.
"""

import json
import os
import signal
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

import angreal  # type: ignore
from harness.binaries import binary, build_binaries
from harness.cloacinactl import cloacinactl, set_profile
from harness.output import flush_each_line, print_final_success, print_section_header
from harness.postgres import RunDatabase, run_database
from harness.processes import print_log_tails, stop_process
from harness.services import SINGLE_TRUST, start_server, wait_server
from harness.steps import run_steps

test = angreal.command_group(name="test", about="Cloacina test suites (unit, integration, e2e, soak)")
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")


BOOTSTRAP_KEY = "test-bootstrap-e2e"
BIND = "127.0.0.1:18082"
BASE_URL = f"http://{BIND}"


@dataclass
class CliLane:
    """What the steps of the lane share."""

    home: Path
    database: RunDatabase
    # The folder of the packages that the lane authors.
    authored: Path
    # Makes the names of this run its own.
    token: str

    @property
    def tenant(self) -> str:
        """The tenant that `tenant_create` makes."""
        return f"e2e_tenant_{self.token}"

    @property
    def pkg_name(self) -> str:
        """The package that `author_a_package` makes."""
        return f"e2e-authored-{self.token}"


@contextmanager
def _lane(database: RunDatabase) -> Iterator[CliLane]:
    """A server on `database`, with its home in a folder that goes at the end."""
    with tempfile.TemporaryDirectory() as home_s, tempfile.TemporaryDirectory() as authored_s:
        home = Path(home_s)
        server = start_server(home, database.url, BIND, BOOTSTRAP_KEY, SINGLE_TRUST)
        try:
            wait_server(BIND, server)
            yield CliLane(home, database, Path(authored_s), token=str(int(time.time())))
        except BaseException:
            print_log_tails(home / "server.log")
            raise
        finally:
            stop_process(server)


def _json_answer(home: Path, label: str, what: str, *args: str):
    """The JSON that `cloacinactl -o json <args>` prints. Raises with the whole
    answer when the command fails or prints no JSON."""
    code, out, stderr = cloacinactl(home, "-o", "json", *args, check=False)
    shown = f"  exit={code}\n  stdout={out!r}\n  stderr={stderr!r}"
    if code != 0 or not out.strip():
        raise AssertionError(f"{label}: {what} unexpected\n{shown}")
    try:
        return json.loads(out)
    except json.JSONDecodeError as error:
        raise AssertionError(f"{label}: {what} stdout not JSON: {error}\n{shown}") from error


def health_answers(lane: CliLane) -> None:
    """`/health` answers without the CLI, so a failure of the next step is a fault of the CLI."""
    with urllib.request.urlopen(f"{BASE_URL}/health", timeout=2.0) as resp:
        print(f"  diag: /health → {resp.status}, headers={dict(resp.headers)}")


def server_health(lane: CliLane) -> None:
    """`server health` prints `up`."""
    home = lane.home
    # ClientContext::resolve requires --api-key even though health
    # doesn't use it (the handler's `Err(_) => eprintln!("down")`
    # arm fires before the actual HTTP probe otherwise).
    code, out, stderr = cloacinactl(
        home,
        "--server", BASE_URL,
        "--api-key", BOOTSTRAP_KEY,
        "server", "health",
        check=False,
    )
    if code != 0 or out.strip() != "up":
        raise AssertionError(
            f"server health mismatch: code={code} out={out!r} stderr={stderr!r}"
        )
    print("  ok: server health")


def profile_gives_the_server(lane: CliLane) -> None:
    """With a profile no command needs `--server`."""
    home = lane.home
    set_profile(home, BASE_URL, BOOTSTRAP_KEY)
    code, out, _ = cloacinactl(home, "server", "health")
    assert code == 0, f"profile-resolved server health failed: {out!r}"
    print("  ok: profile-resolved server health")


def unreachable_server_exits_2(lane: CliLane) -> None:
    """An unreachable server gives exit 2."""
    home = lane.home
    # Provide --api-key so we test actual network failure, not
    # ClientContext resolution failure.
    code, _, _ = cloacinactl(
        home,
        "--server", "http://127.0.0.1:59999",
        "--api-key", BOOTSTRAP_KEY,
        "server", "health",
        check=False,
    )
    assert code == 2, f"expected exit 2 for unreachable server, got {code}"
    print("  ok: exit 2 on unreachable server")


def invalid_key_exits_4(lane: CliLane) -> None:
    """An invalid key gives exit 4."""
    home = lane.home
    code, _, stderr = cloacinactl(
        home,
        "--api-key", "not-a-real-key",
        "package", "list",
        check=False,
    )
    assert code == 4, f"expected exit 4 for bad key, got {code} (stderr={stderr!r})"
    print("  ok: exit 4 on invalid api key")


def missing_package_exits_3(lane: CliLane) -> None:
    """A package that is not there gives exit 3."""
    home = lane.home
    code, _, _ = cloacinactl(
        home,
        "package", "inspect", "00000000-0000-0000-0000-000000000000",
        check=False,
    )
    assert code == 3, f"expected exit 3 for missing package, got {code}"
    print("  ok: exit 3 on not-found")


def package_list_is_empty(lane: CliLane) -> None:
    """`package list` of a new server has no items."""
    home = lane.home
    code, out, _ = cloacinactl(home, "package", "list")
    assert code == 0 and ("No items" in out or out.strip() == ""), (
        f"package list should be empty: code={code} out={out!r}"
    )
    print("  ok: package list empty")


def package_list_as_json(lane: CliLane) -> None:
    """`package list -o json` gives an array."""
    home = lane.home
    code, out, _ = cloacinactl(home, "-o", "json", "package", "list")
    parsed = json.loads(out)
    assert isinstance(parsed, list), (
        f"package list -o json should render an array, got {parsed!r}"
    )
    print("  ok: package list -o json parses")


def key_list_as_json(lane: CliLane) -> None:
    """`key list -o json` gives the bootstrap key."""
    home = lane.home
    # The bootstrap key exists, so a correct `items`-aware read returns a
    # non-empty array of key objects. Guards the CLI list commands against
    # the unified-envelope key drift that broke `package list`.
    code, out, _ = cloacinactl(home, "-o", "json", "key", "list")
    keys = json.loads(out)
    assert isinstance(keys, list) and keys and all("id" in k for k in keys), (
        f"key list should return the bootstrap key(s) as an items array: {out!r}"
    )
    print("  ok: key list returns items envelope (non-empty)")


def tenant_create(lane: CliLane) -> None:
    """`tenant create` gives the name of the tenant back (API-01)."""
    home = lane.home
    parsed = _json_answer(home, "API-01", "tenant create",
        "tenant", "create", lane.tenant,
        "--description", "e2e fixture",
        "--password", "e2e-test-pass",
    )
    assert parsed.get("name") == lane.tenant, (
        f"API-01: tenant create response should echo `name`, got {parsed!r}"
    )
    print("  ok: API-01 tenant create round-trips")


def tenant_list(lane: CliLane) -> None:
    """`tenant list` has the new tenant (API-03)."""
    home = lane.home
    parsed = _json_answer(home, "API-03", "tenant list", "tenant", "list")
    assert isinstance(parsed, list), (
        f"API-03: tenant list JSON should render the items array, got {parsed!r}"
    )
    assert any(t.get("name") == lane.tenant for t in parsed), (
        f"API-03: newly created tenant {lane.tenant} missing from list"
    )
    print("  ok: API-03 tenant list renders items envelope")


def refused_request_has_an_error_envelope(lane: CliLane) -> None:
    """A 4xx answer of a handler has `code` and `error` (API-06)."""
    # Hit an authenticated endpoint with a missing/bad auth header
    # so we exercise an actual handler-emitted ApiError. Note:
    # axum's JSON extractor rejects malformed bodies BEFORE the
    # handler runs and emits plain-text 422; that path is not
    # ApiError-shaped today and is a documented follow-up
    # (custom Json extractor wrapping ApiError).
    req = urllib.request.Request(
        f"{BASE_URL}/v1/tenants",
        method="GET",
        headers={"Authorization": "Bearer not-a-real-key"},
    )
    try:
        urllib.request.urlopen(req)
        raise AssertionError("expected unauth GET /v1/tenants to 401")
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            body = json.loads(raw)
        except json.JSONDecodeError as je:
            print(f"!! API-06 4xx body not JSON: {je}")
            print(f"!! status={e.code}")
            print(f"!! body={raw!r}")
            raise AssertionError("API-06: 4xx body not JSON (see prints above)")
        assert "code" in body, f"API-06: envelope missing `code`: {body!r}"
        assert "error" in body, f"API-06: envelope missing `error`: {body!r}"
    print("  ok: API-06 envelope has `code` + `error`")


def health_has_a_request_id(lane: CliLane) -> None:
    """`/health` has the `x-request-id` header (API-08)."""
    # The middleware is global so health probes get tagged too.
    req = urllib.request.Request(f"{BASE_URL}/health")
    with urllib.request.urlopen(req) as resp:
        xrid = resp.headers.get("x-request-id")
        assert xrid is not None and len(xrid) > 0, (
            "API-08: /health response missing x-request-id"
        )
    print("  ok: API-08 health response carries x-request-id")


def execution_list_by_status(lane: CliLane) -> None:
    """`execution list --status` is accepted (API-02). No execution exists yet."""
    home = lane.home
    parsed = _json_answer(home, "API-02", "execution list",
        "--tenant", lane.tenant,
        "execution", "list",
        "--status", "Failed",
    )
    assert isinstance(parsed, list), (
        f"API-02: execution list with filter should render array, got {parsed!r}"
    )
    print("  ok: API-02 execution list --status accepted")


def trigger_list_by_page(lane: CliLane) -> None:
    """`trigger list --limit --offset` is accepted (API-10)."""
    home = lane.home
    parsed = _json_answer(home, "API-10", "trigger list",
        "--tenant", lane.tenant,
        "trigger", "list",
        "--limit", "5",
        "--offset", "0",
    )
    assert isinstance(parsed, list), (
        f"API-10: trigger list with pagination should render array, got {parsed!r}"
    )
    print("  ok: API-10 trigger list --limit/--offset accepted")


def author_a_package(lane: CliLane) -> None:
    """Scaffold a package, edit it, validate it, pack it, and validate the archive."""
    home = lane.home
    authored, pkg_name, token = lane.authored, lane.pkg_name, lane.token
    pkg_dir = authored / pkg_name
    # scaffold a canonical Python package (CLOACINA-T-0678)
    cloacinactl(
        home, "package", "new", pkg_name,
        "--lang", "python", "--path", str(pkg_dir),
    )
    tasks_py = pkg_dir / "workflow" / pkg_name.replace("-", "_") / "tasks.py"
    assert tasks_py.exists(), f"scaffold missing {tasks_py}"

    # "sed in some stuff" — an author edits the generated task
    src = tasks_py.read_text()
    src = src.replace(
        'context.set("hello", "world")',
        f'context.set("authored_token", "{token}")',
    )
    tasks_py.write_text(src)
    assert "authored_token" in tasks_py.read_text(), (
        f"the edit of {tasks_py} did not apply: the scaffold has no "
        "'context.set(\"hello\", \"world\")' line"
    )

    # validate the edited source dir (CLOACINA-T-0679)
    code, out, _ = cloacinactl(home, "package", "validate", str(pkg_dir))
    assert code == 0 and "valid" in out, f"validate(dir) failed: {out!r}"

    # pack into a .cloacina archive (CLOACINA-T-0665)
    archive = authored / f"{pkg_name}.cloacina"
    cloacinactl(home, "package", "pack", str(pkg_dir), "--out", str(archive))
    assert archive.exists(), "pack did not produce an archive"

    # validate accepts the packed archive too
    code, out, _ = cloacinactl(home, "package", "validate", str(archive))
    assert code == 0 and "valid" in out, f"validate(archive) failed: {out!r}"


def pack_signs_a_package(lane: CliLane) -> None:
    """`pack --sign` writes `<archive>.sig` (API-05, CLOACINA-T-1062)."""
    home = lane.home
    authored, pkg_name = lane.authored, lane.pkg_name
    pkg_dir = authored / pkg_name
    # `pack --sign` signs the archive
    # with an Ed25519 key file and writes `<archive>.sig` beside
    # it. stdout stays the archive path; stderr names the
    # signature. The key is made here, mode 600, and never printed.
    key = authored / "signing-key.pem"
    subprocess.run(
        ["openssl", "genpkey", "-algorithm", "ed25519", "-out", str(key)],
        check=True,
        capture_output=True,
    )
    os.chmod(key, 0o600)
    signed = authored / f"{pkg_name}-signed.cloacina"
    sig = Path(f"{signed}.sig")
    code, out, stderr = cloacinactl(
        home, "package", "pack", str(pkg_dir),
        "--out", str(signed), "--sign", str(key),
        check=False,
    )
    if code != 0 or not signed.exists() or not sig.exists():
        raise AssertionError(
            f"API-05: pack --sign should write {signed.name} and {sig.name}\n"
            f"  exit={code}\n  stdout={out!r}\n  stderr={stderr!r}"
        )
    assert sig.stat().st_size > 0, "API-05: the signature file is empty"
    assert Path(out.strip()).name == signed.name, (
        f"API-05: stdout should be the archive path, got {out!r}"
    )
    assert sig.name in stderr, (
        f"API-05: stderr should name the signature file, got {stderr!r}"
    )
    print("  ok: API-05 pack --sign writes <archive>.sig")


def pack_refuses_a_bad_key(lane: CliLane) -> None:
    """A key file that is not an Ed25519 key is refused, and no signature is written."""
    home = lane.home
    authored, pkg_name = lane.authored, lane.pkg_name
    pkg_dir = authored / pkg_name
    bad_key = authored / "not-a-key.pem"
    bad_key.write_text("not-a-real-key")
    os.chmod(bad_key, 0o600)
    refused = authored / f"{pkg_name}-refused.cloacina"
    code, _, stderr = cloacinactl(
        home, "package", "pack", str(pkg_dir),
        "--out", str(refused), "--sign", str(bad_key),
        check=False,
    )
    assert code != 0 and "is not a signing key" in stderr, (
        f"API-05: a bad key should be refused; code={code} stderr={stderr!r}"
    )
    assert not Path(f"{refused}.sig").exists(), (
        "API-05: a refused key wrote a signature"
    )
    print("  ok: API-05 pack --sign refuses a file that is not a key")


def upload_the_authored_package(lane: CliLane) -> None:
    """The server accepts the authored package."""
    home = lane.home
    archive = lane.authored / f"{lane.pkg_name}.cloacina"
    # The server parses package.toml,
    # stores the source package, and returns a package id. NOTE:
    # this lane runs only the server (no cloacina-compiler service),
    # so the package stays `pending` and never reaches `success` /
    # `package list` here — the build→success→list path is covered
    # by the compiler e2e + the demo stack. The author-DX contract
    # this scenario locks is: scaffold → edit → validate → pack →
    # upload produces a package the server *accepts*.
    code, out, stderr = cloacinactl(
        home, "--tenant", lane.tenant,
        "package", "upload", str(archive),
        check=False,
    )
    assert code == 0, (
        f"package upload failed: code={code} out={out!r} stderr={stderr!r}"
    )
    package_id = out.strip()
    assert package_id, (
        f"upload returned no package id (stdout empty); stderr={stderr!r}"
    )
    print("  ok: authored python/workflow new→edit→validate→pack→upload "
          f"accepted (package_id={package_id})")


def author_the_other_kinds(lane: CliLane) -> None:
    """The graph and cron kinds go the same way (CLOACINA-T-0680)."""
    home = lane.home
    authored, token = lane.authored, lane.token
    # (scaffold → validate → pack → upload-accept). A Python cron
    # scaffold exists now (`@cloaca.trigger(on=..., cron=...)`),
    # so both languages round-trip the cron kind (CLOACINA-T-1142).
    for lang, kind in [("python", "graph"), ("rust", "cron"), ("python", "cron")]:
        kname = f"e2e-{lang}-{kind}-{token}"
        kdir = authored / kname
        cloacinactl(
            home, "package", "new", kname,
            "--lang", lang, "--kind", kind, "--path", str(kdir),
        )
        code, out, _ = cloacinactl(home, "package", "validate", str(kdir))
        assert code == 0 and "valid" in out, (
            f"validate({lang}/{kind}) failed: {out!r}"
        )
        karchive = authored / f"{kname}.cloacina"
        cloacinactl(home, "package", "pack", str(kdir), "--out", str(karchive))
        code, out, stderr = cloacinactl(
            home, "--tenant", lane.tenant, "package", "upload",
            str(karchive), check=False,
        )
        assert code == 0 and out.strip(), (
            f"upload({lang}/{kind}) failed: code={code} out={out!r} stderr={stderr!r}"
        )
        print(f"  ok: authored {lang}/{kind} new→validate→pack→upload accepted")


def follow_execution_events(lane: CliLane) -> None:
    """`execution events --follow` gets a new event and acks it (CLOACINA-T-0629)."""
    home = lane.home
    database = lane.database
    #
    # We bypass the runner and directly INSERT a delivery_outbox
    # row to keep the test self-contained: the substrate doesn't
    # care how rows arrive (any insert fires the postgres NOTIFY
    # trigger from migration 028), so we exercise the wake →
    # relay → sink → WS push → CLI ack → mark_acked path with a
    # synthetic event. Admin (bootstrap) auth → tenant=NULL →
    # the global outbox, `cloacina_global.delivery_outbox` since
    # CLOACINA-T-1080 moved it out of `public`.
    # ─────────────────────────────────────────────────────────
    fake_exec_id = str(uuid.uuid4())
    recipient = f"exec_events:{fake_exec_id}"
    event_payload = {
        "id": str(uuid.uuid4()),
        "workflow_execution_id": fake_exec_id,
        "task_execution_id": None,
        "event_type": "substrate_smoke",
        "event_data": "hello-from-e2e",
        "created_at": "2026-05-28T00:00:00Z",
    }
    payload_bytes = json.dumps(event_payload).encode()
    payload_hex = payload_bytes.hex()

    # Start CLI in --follow mode (background); capture stdout.
    follow_cmd = [
        binary("cloacinactl"),
        "--home", str(home),
        "execution", "events", fake_exec_id,
        "--follow",
    ]
    follow_proc = subprocess.Popen(
        follow_cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        # Give the CLI time to mint a ws-ticket, connect, register
        # with the WsDeliverySink, and send Hello. ~1s is plenty
        # on localhost; the relay's own startup catch-up drain has
        # long since completed by the time the e2e suite reaches here.
        time.sleep(1.5)
        if follow_proc.poll() is not None:
            raise AssertionError(
                f"--follow exited unexpectedly before insert: "
                f"code={follow_proc.returncode} stderr={follow_proc.stderr.read()!r}"
            )

        # Insert a substrate row directly. tenant_id NULL (admin auth
        # context); payload = JSON event the CLI will print.
        database.text(
            "INSERT INTO cloacina_global.delivery_outbox "
            "(recipient, kind, tenant_id, payload, delivery_state, "
            "delivery_attempts, created_at) VALUES "
            f"('{recipient}', 'execution_event', NULL, "
            f"'\\x{payload_hex}'::bytea, 'pending', 0, now());"
        )

        # Let the trigger fire → LISTEN delivers → relay drains →
        # WsDeliverySink pushes → CLI prints + acks → mark_acked.
        # Allow a generous budget for the cold WS round-trip.
        deadline = time.time() + 8.0
        state = ""
        while time.time() < deadline:
            time.sleep(0.5)
            state = database.text(
                "SELECT delivery_state FROM cloacina_global.delivery_outbox "
                f"WHERE recipient = '{recipient}' ORDER BY id DESC LIMIT 1;"
            )
            if state == "acked":
                break
        if state != "acked":
            # Pull the CLI's stderr to help diagnose.
            follow_proc.send_signal(signal.SIGTERM)
            try:
                out, err = follow_proc.communicate(timeout=2.0)
            except subprocess.TimeoutExpired:
                follow_proc.kill()
                out, err = follow_proc.communicate()
            raise AssertionError(
                f"substrate contract: row state never reached `acked` "
                f"(last seen: {state!r}).\n"
                f"--follow stdout:\n{out}\n--follow stderr:\n{err}"
            )
        print("  ok: T-0629 substrate JIT delivery + ack (row reached `acked`)")
    finally:
        stop_process(follow_proc, timeout_s=5)


STEPS = (
    health_answers,
    server_health,
    profile_gives_the_server,
    unreachable_server_exits_2,
    invalid_key_exits_4,
    missing_package_exits_3,
    package_list_is_empty,
    package_list_as_json,
    key_list_as_json,
    tenant_create,
    tenant_list,
    refused_request_has_an_error_envelope,
    health_has_a_request_id,
    execution_list_by_status,
    trigger_list_by_page,
    author_a_package,
    pack_signs_a_package,
    pack_refuses_a_bad_key,
    upload_the_authored_package,
    author_the_other_kinds,
    follow_execution_events,
)


@test()
@e2e()
@angreal.command(
    name="cli",
    about="end-to-end cloacinactl integration tests (T-0518)",
    when_to_use=[
        "validating cloacinactl against a live server",
        "pre-release CLI regression check",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
def cli():
    flush_each_line()
    print_section_header("cloacinactl e2e")
    build_binaries("cloacina-server", "cloacinactl", "cloacina-agent")
    with run_database("cli") as database:
        run_steps(_lane(database), STEPS)
    print_final_success("cloacinactl e2e")


@test()
@e2e()
@angreal.command(
    name="default-executor",
    about="boot-time --default-executor hard-match (CLOACI-T-0640)",
    when_to_use=[
        "verifying the server fails fast on an unknown default executor",
        "verifying `--default-executor fleet` boots (fleet executor registers)",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
def default_executor():
    """CLOACINA-T-0640: the executor is a single server-level knob, hard-matched
    against the registered executors at boot.

    - Negative: an unknown key (`--default-executor nope`) must abort startup
      with a clear error rather than silently dispatching all work into the void.
    - Positive: `--default-executor fleet` must boot — the server registers the
      fleet executor when opted in, so validation passes (no agents needed).

    The default (`default`/thread) boot path is already covered by the `cli`
    scenario, which boots with no `--default-executor` flag.
    """
    print_section_header("default-executor boot validation")
    build_binaries("cloacina-server", "cloacinactl", "cloacina-agent")
    with run_database("default-executor") as database:
        _default_executor_scenarios(database.url)


def _default_executor_scenarios(db_url: str):
    """Boot a server with an unknown executor, then one with `fleet`."""

    # --- negative: unknown executor key aborts startup ----------------------
    with tempfile.TemporaryDirectory() as home_s:
        home = Path(home_s)
        # Validation fires after DB connect + executor registration, so the
        # server reaches it quickly and then `run()` returns Err → exit non-zero.
        # `--bind` is required but never actually served (we bail first).
        proc = subprocess.run(
            [
                binary("cloacina-server"), SINGLE_TRUST,
                "--home", str(home),
                "--database-url", db_url,
                "--bind", "127.0.0.1:18085",
                "--default-executor", "nope",
            ],
            capture_output=True,
            text=True,
            timeout=90,
            check=False,
        )
        if proc.returncode == 0:
            raise AssertionError(
                "server booted with an unknown --default-executor 'nope' "
                f"(expected non-zero exit).\nstdout:\n{proc.stdout}\n"
                f"stderr:\n{proc.stderr}"
            )
        combined = (proc.stderr + proc.stdout).lower()
        if "not a registered executor" not in combined:
            raise AssertionError(
                "expected a hard-match error mentioning 'not a registered "
                f"executor'; got exit={proc.returncode}\nstderr:\n{proc.stderr}"
            )
        print("  ok: unknown --default-executor 'nope' fails fast at boot")

    # --- positive: `fleet` boots (fleet executor registered when opted in) --
    bind = "127.0.0.1:18086"
    with tempfile.TemporaryDirectory() as home_s:
        home = Path(home_s)
        server = start_server(
            home, db_url, bind, "test-bootstrap-fleet-boot", SINGLE_TRUST, "--default-executor", "fleet"
        )
        try:
            wait_server(bind, server)
            print("  ok: --default-executor fleet boots and serves /health")
            print_final_success("default-executor boot validation")
        except Exception:
            print_log_tails(home / "server.log")
            raise
        finally:
            stop_process(server)
