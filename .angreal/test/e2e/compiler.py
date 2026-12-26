"""End-to-end test of the compiler service pipeline.

Spins Postgres, server, and compiler as separate subprocesses sharing one
database, then drives the full flow through cloacinactl. Asserts on DB
state (build_status, build_error) and the server's actual runtime
behaviour (workflow run → execution completes).

`STEPS` lists the checks, in order.

All fixtures under examples/fixtures/ are real packaged workflows
(cloacina-workflow + #[workflow] macro); their Cargo.toml's use
`__WORKSPACE__` placeholders that the harness rewrites to absolute paths
at stage time, so the compiler service's `cargo build` can resolve the
unpublished cloacina path-deps from any unpacked tmpdir.
"""

import json
import subprocess
import tempfile
import time
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

import angreal  # type: ignore
from harness.api import request_json
from harness.binaries import build_binaries
from harness.cloacinactl import (
    cloacinactl,
    run_workflow,
    set_profile,
    upload_package,
    wait_build,
    wait_execution,
)
from harness.fixtures import stage_fixture
from harness.output import print_final_success, print_section_header
from harness.paths import REPO_ROOT
from harness.postgres import RunDatabase, run_database
from harness.processes import print_log_tails, require_free_ports, stop_process
from harness.services import (
    SINGLE_TRUST,
    start_compiler,
    start_server,
    wait_compiler,
    wait_server,
)
from harness.steps import run_steps

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

BOOTSTRAP_KEY = "test-bootstrap-compiler-e2e"
SERVER_BIND = "127.0.0.1:18083"
COMPILER_BIND = "127.0.0.1:19003"


def _poll_instance_fire(
    database: RunDatabase,
    workflow_name: str,
    instance_name: str,
    timeout_s: float = 120.0,
) -> tuple[str, dict]:
    """Wait for a NAMED INSTANCE's cron schedule to actually fire, and return
    `(execution_id, context)` for the run it produced (CLOACINA-T-0927).

    This is the assertion CLOACINA-T-0894 could not make: that an instance created over
    HTTP is picked up by the scheduler and fires with its bound params merged
    into the run's context. Nothing short of a live server proves it.

    The context is read straight from the DB because the executions API exposes
    only status — `ExecutionDetail` carries no context — so there is no HTTP
    channel for this. The schedule row is matched on `instance_name` so a
    concurrent anonymous schedule for the same workflow can't be mistaken for
    the instance's own fire.
    """
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        rows = database.text(
            "SELECT we.id::text || '|' || c.value "
            "FROM public.workflow_executions we "
            "JOIN public.contexts c ON c.id = we.context_id "
            "JOIN public.schedule_executions se "
            "  ON se.workflow_execution_id = we.id "
            "JOIN public.schedules s ON s.id = se.schedule_id "
            f"WHERE s.workflow_name = '{workflow_name}' "
            f"  AND s.instance_name = '{instance_name}' "
            "ORDER BY we.created_at DESC LIMIT 1;"
        ).strip()
        if rows:
            exec_id, _, raw = rows.partition("|")
            try:
                return exec_id.strip(), json.loads(raw)
            except json.JSONDecodeError:
                pass
        time.sleep(2.0)
    raise AssertionError(
        f"instance '{instance_name}' of '{workflow_name}' never fired within "
        f"{timeout_s}s (no workflow_execution linked to its schedule)"
    )


@dataclass
class CompilerLane:
    """What the steps of the lane share."""

    home: Path
    database: RunDatabase
    # `--version-deps`: the fixtures have the version dependencies of a user.
    version_deps: bool
    server_url: str = f"http://{SERVER_BIND}"
    # The first package: its staged folder and its id.
    happy_dir: Path | None = None
    happy_id: str = ""
    # The second version of that package.
    upgrade_id: str = ""


@contextmanager
def _lane(database: RunDatabase, version_deps: bool) -> Iterator[CompilerLane]:
    """A server and a compiler on `database`. The home folder stays after the
    run, for its logs."""
    require_free_ports(18083, 19003)
    home = Path(tempfile.mkdtemp(prefix="compiler-e2e-"))
    print(f"compiler-e2e home: {home}")
    server_proc: subprocess.Popen | None = None
    compiler_proc: subprocess.Popen | None = None
    try:
        server_proc = start_server(
            home, database.url, SERVER_BIND, BOOTSTRAP_KEY, SINGLE_TRUST, "--verbose"
        )
        wait_server(SERVER_BIND, server_proc)
        print("  ok: server up")

        # With --version-deps the manifest has the version dependencies that a
        # user writes, and --dev-workspace gives the local crates
        # (CLOACINA-T-0887). The path dependencies do not need it.
        dev_workspace = ["--dev-workspace", str(REPO_ROOT)] if version_deps else []
        compiler_proc = start_compiler(home, database.url, COMPILER_BIND, "--verbose", *dev_workspace)
        wait_compiler(COMPILER_BIND, compiler_proc)
        print("  ok: compiler up")

        lane = CompilerLane(home, database, version_deps)
        set_profile(home, lane.server_url, BOOTSTRAP_KEY, COMPILER_BIND)
        yield lane
    except BaseException:
        print_log_tails(home / "server.log", home / "compiler.log")
        raise
    finally:
        stop_process(compiler_proc)
        stop_process(server_proc)


def status_covers_server_and_compiler(lane: CompilerLane) -> None:
    """`cloacinactl status` names the server and the compiler."""
    home = lane.home
    code, out, _ = cloacinactl(home, "status")
    assert code == 0, f"composite status failed: {out!r}"
    assert "server" in out and "compiler" in out, out
    print("  ok: composite status covers server + compiler")


def package_builds(lane: CompilerLane) -> None:
    """Upload, compile, and `build_status = success`."""
    home = lane.home
    # First run cold-compiles cloacina + ~100 transitive deps; subsequent
    # runs hit the shared target cache and finish in <30s.
    lane.happy_dir = stage_fixture(
        home, "compiler-happy-rust", version_dependencies=lane.version_deps
    )
    print("  compiling happy fixture "
          f"({'version-dep manifest' if lane.version_deps else 'path-dep escape hatch'}; "
          "first run: ~5-10 min cold build; subsequent: <30s)")
    lane.happy_id = upload_package(home, lane.happy_dir)
    body = wait_build(home, lane.happy_id, {"success"}, timeout_s=900.0)
    assert body.get("build_status") == "success", body
    assert body.get("build_error") in (None, "", "null"), body
    print("  ok: happy path → build_status = success")


def built_package_has_its_workflow_and_task_graph(lane: CompilerLane) -> None:
    """The row of a built package has the workflow name and the task graph."""
    # Guards CLOACINA-T-0663 / CLOACINA-T-0671 / CLOACINA-T-0672: after a successful build the
    # row must persist the executable workflow name (distinct from the
    # package name) and the task list with dependency edges, and the
    # workflow-detail API must surface both (this is what the UI executes
    # by and renders as a DAG).
    detail = request_json(
        "GET", f"{lane.server_url}/v1/tenants/public/workflows/{lane.happy_id}", BOOTSTRAP_KEY
    )
    assert detail.get("workflow_name") == "compiler_happy_workflow", (
        "workflow_name must be the #[workflow(name=...)] value, not the "
        f"package name: {detail!r}"
    )
    assert detail["workflow_name"] != detail.get("package_name"), detail
    assert detail.get("tasks"), f"expected non-empty tasks: {detail!r}"
    task_graph = detail.get("task_graph") or []
    assert task_graph, f"expected non-empty task_graph: {detail!r}"
    assert {n["id"] for n in task_graph} == set(detail["tasks"]), detail
    print(
        "  ok: workflow_name + tasks + task_graph populated "
        "(T-0663/0671/0672)"
    )


def broken_package_fails_its_build(lane: CompilerLane) -> None:
    """A cargo error gives `build_status = failed` and a `build_error`."""
    home = lane.home
    broken_dir = stage_fixture(home, "compiler-broken-rust")
    broken_id = upload_package(home, broken_dir)
    body = wait_build(home, broken_id, {"failed"}, timeout_s=300.0)
    err = body.get("build_error") or ""
    assert err, f"expected non-empty build_error, got: {body!r}"
    print(
        f"  ok: failed-build path → build_status = failed "
        f"({len(err)}-byte build_error captured)"
    )


def same_bytes_give_the_same_package(lane: CompilerLane) -> None:
    """A second upload of the same bytes gives the same id and no new build."""
    home = lane.home
    happy_dir, happy_id = lane.happy_dir, lane.happy_id
    _, out, _ = cloacinactl(
        home, "package", "upload", str(home / f"{happy_dir.name}.cloacina")
    )
    reupload_id = out.strip().splitlines()[-1].strip()
    assert reupload_id == happy_id, (
        f"re-upload of identical bytes should return the same id; "
        f"got {reupload_id!r} vs original {happy_id!r}"
    )
    body = json.loads(
        cloacinactl(home, "-o", "json", "package", "inspect", happy_id)[1]
    )
    assert body.get("build_status") == "success", body
    print("  ok: content-hash reuse → idempotent, no re-queue")


def stale_build_is_built_again(lane: CompilerLane) -> None:
    """The sweeper takes back a build with an old heartbeat."""
    home, database = lane.home, lane.database
    stale_dir = stage_fixture(
        home, "compiler-happy-rust", rename_to="compiler-stale-rust"
    )
    stale_id = upload_package(home, stale_dir)
    database.text(
        f"UPDATE public.workflow_packages "
        f"SET build_status='building', "
        f"    build_claimed_at = NOW() - INTERVAL '10 minutes' "
        f"WHERE id = '{stale_id}';"
    )
    wait_build(home, stale_id, {"success"}, timeout_s=300.0)
    print("  ok: stale-heartbeat recovered by sweeper → re-built")


def built_workflow_runs(lane: CompilerLane) -> None:
    """The reconciler loads the built package, and a run of it completes."""
    home = lane.home
    # Happy fixture already compiled → success. Wait for the reconciler
    # to actually load it into the runner, then run it and assert the
    # execution completes. `run_workflow` retries until the
    # runner's registry has the workflow.
    execution_id = run_workflow(
        home, "compiler_happy_workflow", timeout_s=120.0
    )
    print(f"  triggered execution: {execution_id}")
    status = wait_execution(
        home, execution_id, timeout_s=60.0
    )
    assert status == "Completed", (
        f"execution {execution_id} ended in status {status!r}"
    )
    print(f"  ok: reconciler end-to-end → execution {status}")


def instance_fixture_loads(lane: CompilerLane) -> None:
    """The package with declared params is built and loaded."""
    home = lane.home
    # CLOACINA-T-0894 shipped the instance surface with only unit-level proof. This
    # is the lane that proves the FEATURE rather than the endpoint: create
    # a named instance over HTTP against a live server and watch its cron
    # schedule fire with the bound params merged into the run's context.
    inst_dir = stage_fixture(
        home, "instance-params-rust", version_dependencies=lane.version_deps
    )
    print("  compiling instance-params fixture")
    inst_id = upload_package(home, inst_dir)
    body = wait_build(home, inst_id, {"success"}, timeout_s=900.0)
    assert body.get("build_status") == "success", body

    # Wait for the reconciler to load it — declared params are read from
    # the registry, so creating an instance before the load would skip
    # validation (it fails OPEN by design) and prove nothing.
    #
    # A VALID context is mandatory here: `region` is declared required, so
    # a bare run is rejected by the execute route's own validation and this
    # would spin to timeout on a validation error while the workflow was
    # loaded all along. (That rejection is itself proof the execute route
    # validates against a live server — asserted explicitly below for the
    # instance path.)
    run_workflow(
        home,
        "instance_params_workflow",
        timeout_s=120.0,
        context={"region": "warmup", "batch_size": 1},
    )
    print("  ok: instance fixture built + loaded")


def instance_without_a_required_param_is_refused(lane: CompilerLane) -> None:
    """Creating an instance validates its params."""
    home = lane.home
    # Validation is real: `region` is declared REQUIRED with no default,
    # so an instance that omits it must be refused at CREATE time. This is
    # the whole point of validating at creation rather than at 3am on the
    # first fire.
    code, out, err = cloacinactl(
        home,
        "instance", "create", "instance_params_workflow", "bad_instance",
        "--param", "batch_size=7",
        "--cron", "*/2 * * * * *",
        check=False,
    )
    assert code != 0, (
        "creating an instance without the required param 'region' should "
        f"fail; got exit 0 with: {out!r}"
    )
    combined = (out + err).lower()
    assert "region" in combined, (
        f"rejection should name the missing param; got: {(out + err)!r}"
    )
    print("  ok: missing required param rejected at create time")


def instance_is_listed(lane: CompilerLane) -> None:
    """A created instance is listed, and a refused one is not."""
    home = lane.home
    # Every 2 seconds (6-field cron = seconds precision) so the lane
    # observes a real fire without a long wait.
    cloacinactl(
        home,
        "instance", "create", "instance_params_workflow", "e2e_prod",
        "--param", "region=eu-west",
        "--param", "batch_size=7",
        "--cron", "*/2 * * * * *",
    )
    print("  ok: instance created")

    listed = json.loads(
        cloacinactl(
            home, "-o", "json",
            "instance", "list", "instance_params_workflow",
        )[1]
    )
    # `-o json` renders a list as a bare JSON array; tolerate an enveloped
    # shape too so this doesn't break if the renderer gains one.
    rows = (
        listed
        if isinstance(listed, list)
        else (listed.get("items") or listed.get("data") or [])
    )
    names = [i.get("instance_name") for i in rows]
    assert "e2e_prod" in names, f"created instance not listed: {listed!r}"
    assert "bad_instance" not in names, (
        f"rejected instance must not have been persisted: {listed!r}"
    )
    print("  ok: instance listed (and the rejected one was never stored)")


def instance_fires_with_its_params(lane: CompilerLane) -> None:
    """The cron schedule of the instance fires with the bound params (CLOACINA-T-0927)."""
    home, database = lane.home, lane.database
    inst_exec_id, ctx = _poll_instance_fire(
        database, "instance_params_workflow", "e2e_prod", timeout_s=120.0
    )
    print(f"  instance fired: execution {inst_exec_id}")

    # The bound params must arrive as top-level context keys...
    assert ctx.get("region") == "eu-west", (
        f"bound param 'region' missing/wrong in fired context: {ctx!r}"
    )
    assert ctx.get("batch_size") == 7, (
        f"bound param 'batch_size' missing/wrong in fired context: {ctx!r}"
    )
    # ...and the TASK must have actually seen them, not just the row.
    assert ctx.get("observed_region") == "eu-west", (
        f"task did not observe the bound region: {ctx!r}"
    )
    assert ctx.get("observed_batch_size") == 7, (
        f"task did not observe the bound batch_size: {ctx!r}"
    )
    # Scheduler-reserved keys still win over any binding.
    assert ctx.get("schedule_id"), f"scheduler keys missing: {ctx!r}"
    print(
        "  ok: instance fire delivered bound params to the task "
        "(region=eu-west, batch_size=7)"
    )

    status = wait_execution(
        home, inst_exec_id, timeout_s=60.0
    )
    assert status == "Completed", (
        f"instance execution {inst_exec_id} ended in status {status!r}"
    )
    print(f"  ok: instance execution {status}")


def instance_is_deleted(lane: CompilerLane) -> None:
    """A deleted instance has no schedule row."""
    home, database = lane.home, lane.database
    # Delete stops future fires. Assert the row is gone rather than
    # counting fires, which would race the 2-second schedule.
    cloacinactl(
        home,
        "instance", "delete", "instance_params_workflow", "e2e_prod",
    )
    remaining = database.text(
        "SELECT count(*) FROM public.schedules "
        "WHERE workflow_name = 'instance_params_workflow' "
        "AND instance_name = 'e2e_prod';"
    ).strip()
    assert remaining == "0", f"instance row survived delete: {remaining!r}"
    print("  ok: instance deleted")


def packaged_task_defers(lane: CompilerLane) -> None:
    """A packaged task waits with `defer_until`, and gives its slot back (CLOACINA-T-0897)."""
    home, database = lane.home, lane.database
    # A PACKAGED task taking a handle parameter could not even COMPILE
    # before this ticket (the macro emitted an ungated `::cloacina::`
    # path). Compiling is proven by a unit-level fixture build; what only
    # a live server can show is the rest: that the plugin receives a real
    # task-execution id, calls back into the host mid-execution, and that
    # its concurrency slot is genuinely RELEASED while it waits — the
    # entire point of defer_until.
    defer_dir = stage_fixture(
        home, "defer-handle-rust", version_dependencies=lane.version_deps
    )
    print("  compiling defer-handle fixture")
    defer_id = upload_package(home, defer_dir)
    body = wait_build(home, defer_id, {"success"}, timeout_s=900.0)
    assert body.get("build_status") == "success", body
    print("  ok: packaged task with a handle parameter BUILT")

    defer_exec = run_workflow(
        home, "defer_handle_workflow", timeout_s=120.0
    )
    print(f"  defer execution: {defer_exec}")

    # While it is deferred the row must say so. The fixture waits ~1.2s
    # with a 200ms poll, so this window is real but short — poll for it
    # rather than sleeping a fixed amount and hoping.
    saw_deferred = False
    deadline = time.time() + 30.0
    while time.time() < deadline:
        sub = database.text(
            "SELECT COALESCE(sub_status,'') FROM public.task_executions "
            f"WHERE workflow_execution_id = '{defer_exec}';"
        ).strip()
        if "Deferred" in sub:
            saw_deferred = True
            break
        if cloacinactl(
            home, "-o", "json", "execution", "status", defer_exec
        )[1].find("Completed") != -1:
            break
        time.sleep(0.2)
    assert saw_deferred, (
        "task never reported sub_status=Deferred — the host callback that "
        "marks a deferral did not run"
    )
    print("  ok: task observed in Deferred state (host callback ran)")

    status = wait_execution(
        home, defer_exec, timeout_s=60.0
    )
    assert status == "Completed", (
        f"deferred execution {defer_exec} ended in {status!r} — it should "
        "reclaim its slot and finish"
    )

    # The final context proves BOTH halves of the round trip: the plugin
    # was told a real task-execution id (not an empty string), and it
    # resumed after the deferral rather than erroring out of it.
    ctx = json.loads(
        database.text(
            "SELECT c.value FROM public.contexts c "
            "JOIN public.workflow_executions we ON we.context_id = c.id "
            f"WHERE we.id = '{defer_exec}';"
        ).strip()
    )
    observed_id = ctx.get("observed_task_execution_id") or ""
    assert len(observed_id) >= 32, (
        "plugin did not receive a real task-execution id "
        f"(got {observed_id!r}) — the v6 wire field is not arriving"
    )
    assert ctx.get("deferred_and_resumed") is True, (
        f"task did not resume after deferring: {ctx!r}"
    )
    print(
        "  ok: packaged defer_until round-tripped "
        f"(task id {observed_id[:8]}…, slot released and reclaimed)"
    )


def upgrade_supersedes(lane: CompilerLane) -> None:
    """A new version supersedes the old one after its build (CLOACINA-T-1018)."""
    home, database = lane.home, lane.database
    happy_id = lane.happy_id
    # Upload a new version of the same package. The new row is a
    # candidate with its own UUID; the old row stays active until the
    # build of the new one succeeds, then the two are swapped
    # (CLOACINA-T-1018). After the swap: one non-superseded row per name.
    upgrade_dir = stage_fixture(
        home,
        "compiler-happy-rust",
        version="0.2.0",
        suffix="-v2",
    )
    upgrade_id = lane.upgrade_id = upload_package(home, upgrade_dir)
    wait_build(home, upgrade_id, {"success"}, timeout_s=300.0)
    assert upgrade_id != happy_id, (
        f"upgrade should yield a new package_id; got {upgrade_id!r} "
        f"same as v1 {happy_id!r}"
    )
    v1_row = database.text(
        f"SELECT superseded FROM public.workflow_packages WHERE id = '{happy_id}';"
    )
    v2_row = database.text(
        f"SELECT superseded FROM public.workflow_packages WHERE id = '{upgrade_id}';"
    )
    assert v1_row.strip() in ("t", "true"), f"v1 should be superseded, got {v1_row!r}"
    assert v2_row.strip() in ("f", "false"), f"v2 should be active, got {v2_row!r}"
    active_count = database.text(
        "SELECT COUNT(*) FROM public.workflow_packages "
        "WHERE package_name = 'compiler-happy-rust' AND NOT superseded;"
    )
    assert active_count.strip() == "1", (
        f"exactly one active row expected for compiler-happy-rust, got {active_count!r}"
    )
    print("  ok: upgrade path → old superseded, new active")


def rollback_supersedes(lane: CompilerLane) -> None:
    """A rollback is a new version with older source (CLOACINA-T-0497)."""
    home, database = lane.home, lane.database
    happy_id, upgrade_id = lane.happy_id, lane.upgrade_id
    # Versions are monotonic (UNIQUE(name, version)), so rollback means
    # a *new* version string carrying older source. Upload v0.3.0 with
    # the v1 task body — supersedes v0.2.0 and lands as a fresh UUID.
    rollback_dir = stage_fixture(
        home,
        "compiler-happy-rust",
        version="0.3.0",
        suffix="-rollback",
    )
    rollback_id = upload_package(home, rollback_dir)
    wait_build(home, rollback_id, {"success"}, timeout_s=300.0)
    assert rollback_id != happy_id and rollback_id != upgrade_id, (
        f"rollback should yield a fresh package_id; got {rollback_id!r}"
    )
    v2_after = database.text(
        f"SELECT superseded FROM public.workflow_packages WHERE id = '{upgrade_id}';"
    )
    rollback_row = database.text(
        f"SELECT superseded FROM public.workflow_packages WHERE id = '{rollback_id}';"
    )
    assert v2_after.strip() in ("t", "true"), (
        f"v2 should be superseded after rollback, got {v2_after!r}"
    )
    assert rollback_row.strip() in ("f", "false"), (
        f"rollback row should be active, got {rollback_row!r}"
    )
    active_count = database.text(
        "SELECT COUNT(*) FROM public.workflow_packages "
        "WHERE package_name = 'compiler-happy-rust' AND NOT superseded;"
    )
    assert active_count.strip() == "1", (
        f"exactly one active row expected after rollback, got {active_count!r}"
    )
    print("  ok: rollback path → v2 superseded, older bytes active under new id")


def concurrent_uploads_give_one_row(lane: CompilerLane) -> None:
    """Two uploads of one version at the same time give one row (CLOACINA-T-0497)."""
    home, database = lane.home, lane.database
    # Two parallel uploads of a fresh (name, version). Exactly one
    # must succeed; the other must lose cleanly with a user-visible
    # "package already exists" error. DB invariant: one active row.
    # No split-brain, no duplicate rows under the partial unique index.
    concurrent_dir = stage_fixture(
        home,
        "compiler-happy-rust",
        rename_to="compiler-concurrent-rust",
    )
    archive = home / f"{concurrent_dir.name}.cloacina"
    cloacinactl(
        home, "package", "pack", str(concurrent_dir), "--out", str(archive)
    )

    def do_upload() -> tuple[int, str, str]:
        return cloacinactl(
            home, "package", "upload", str(archive), check=False
        )

    with ThreadPoolExecutor(max_workers=2) as pool:
        f1 = pool.submit(do_upload)
        f2 = pool.submit(do_upload)
        r1 = f1.result()
        r2 = f2.result()

    # Either both succeed (second hit the hash-dedup idempotent branch)
    # or one wins + one loses with 409/PackageExists. Both are correct
    # outcomes per the audit ("only one wins, no corruption").
    outcomes = sorted([(r1[0], r1[1], r1[2]), (r2[0], r2[1], r2[2])])
    success_count = sum(1 for (code, _, _) in outcomes if code == 0)
    assert success_count >= 1, (
        f"at least one concurrent upload must succeed; got {outcomes!r}"
    )
    if success_count == 1:
        loser = next(err for (code, _, err) in outcomes if code != 0)
        assert "already exists" in loser.lower() or "packageexists" in loser.lower(), (
            f"losing upload must report PackageExists, got: {loser!r}"
        )

    active_count = database.text(
        "SELECT COUNT(*) FROM public.workflow_packages "
        "WHERE package_name = 'compiler-concurrent-rust' AND NOT superseded;"
    )
    assert active_count.strip() == "1", (
        f"exactly one active row expected after concurrent upload, "
        f"got {active_count!r}"
    )
    total_count = database.text(
        "SELECT COUNT(*) FROM public.workflow_packages "
        "WHERE package_name = 'compiler-concurrent-rust';"
    )
    assert total_count.strip() == "1", (
        f"no duplicate rows expected; DB has {total_count!r} rows for "
        "compiler-concurrent-rust"
    )
    print(
        f"  ok: concurrent uploads → {success_count}/2 succeeded, one "
        "active row, no split-brain"
    )


STEPS = (
    status_covers_server_and_compiler,
    package_builds,
    built_package_has_its_workflow_and_task_graph,
    broken_package_fails_its_build,
    same_bytes_give_the_same_package,
    stale_build_is_built_again,
    built_workflow_runs,
    instance_fixture_loads,
    instance_without_a_required_param_is_refused,
    instance_is_listed,
    instance_fires_with_its_params,
    instance_is_deleted,
    packaged_task_defers,
    upgrade_supersedes,
    rollback_supersedes,
    concurrent_uploads_give_one_row,
)


@test()
@e2e()
@angreal.command(
    name="compiler",
    about="end-to-end cloacina-compiler integration tests (T-0527)",
    when_to_use=[
        "validating cloacina-compiler against reconciler end-to-end",
        "pre-release build-queue regression check",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
@angreal.argument(
    name="version_deps",
    long="version-deps",
    help=(
        "Author the happy-path fixture with version deps (`cloacina-workflow = "
        '"0.10"` — the manifest shape `cloacinactl package new` gives users) '
        "instead of __WORKSPACE__ path deps. Still compiles THIS checkout: the "
        "compiler gets --dev-workspace, which patches those deps to the local "
        "crates/ (offline; crates.io is never contacted). CLOACI-T-0887."
    ),
    takes_value=False,
    is_flag=True,
)
def compiler(version_deps=False):
    print_section_header("cloacina-compiler e2e")
    if version_deps:
        print(
            "  MODE: --version-deps — user-shaped manifest (version deps), "
            "resolved to the LOCAL dev workspace via --dev-workspace (offline; "
            "crates.io never contacted)"
        )
    build_binaries("cloacina-server", "cloacina-compiler", "cloacinactl")
    with run_database("compiler") as database:
        run_steps(_lane(database, version_deps), STEPS)
    print_final_success("cloacina-compiler e2e")
