"""Step definitions of the chapter "Upgrade" (CLOACINA-T-1046, CLOACINA-T-1368).

The world is `upgrade_world.UpgradeWorld`, set up by `angreal test bdd
upgrade` on the previous release. The second scenario does the upgrade and
keeps what it sees in `world.observed`; each later scenario judges one check
of note n-1 of CLOACINA-T-1046 by name. Two features: a rolling upgrade, and
a full stop (`--mode full-stop`), where the checks mean what note n-5 of
CLOACINA-T-1046 says. On another world (the standing deployment) the
Background step says "cannot judge": the chapter needs its own driver.
"""

from __future__ import annotations

import time

from . import upgrade_plan
from .gherkin import CannotJudge, StepRegistry
from .suite import builds
from .upgrade_world import (LATE_VERSION, LONG_HOLD_SECONDS, PY_PACKAGE, PY_WORKFLOW,
                            RUST_PACKAGE, RUST_WORKFLOW, SHORT_HOLD_SECONDS, TERMINAL)

steps = StepRegistry()

CHAPTER = "upgrade"
FEATURES = ("features/upgrade/rolling_upgrade.feature",
            "features/upgrade/full_stop_upgrade.feature")

# How long a fire may take to show after its minute, and how long the server
# may take to record the interface of a package after the compilers start.
FIRE_LAG_SECONDS = 90
INTERFACE_WAIT_SECONDS = 900


def _wait(seconds, check, every=10):
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() >= deadline:
            return value
        time.sleep(every)


def _need(world, key, what):
    """The evidence the upgrade scenario kept under `key`, or "cannot judge"."""
    if not getattr(world, "upgraded", False) or key not in world.observed:
        raise CannotJudge(f"{what} was not recorded: the upgrade scenario did not get that far "
                          "(see its result)")
    return world.observed[key]


def _upgrade_world(world):
    if not hasattr(world, "observed") or not hasattr(world, "previous"):
        raise CannotJudge("this chapter runs only under `angreal test bdd upgrade`, which "
                          "installs the previous release and upgrades it")


# --- Background -----------------------------------------------------------------

@steps.given("the previous release runs in Kubernetes with two server replicas, a compiler "
             "and an agent for each team")
def bg_previous(world):
    _upgrade_world(world)
    world.note(f"previous release {world.previous.label} ({world.previous.version}); "
               f"build under test {world.current.label} ({world.current.version})")


# --- Scenario 1: work on the previous release -----------------------------------

@steps.given("team A and team B each have a Rust and a Python package, published with the "
             "previous release's cloacinactl")
def s1_packages(world):
    for tenant in world.tenants:
        rows = world.publish_previous_packages(tenant)
        world.note(f"{tenant}: " + ", ".join(
            f"{name} {row.get('version')} {row.get('build_status')}" for name, row in rows.items()))


@steps.given("team A and team B each have a schedule that fires every minute")
def s1_schedules(world):
    for tenant in world.tenants:
        world.note(f"{tenant}: schedule {world.make_schedule(tenant)}")
    world.observed["schedules_made"] = time.time()


@steps.when("team A and team B each start a long task on an agent")
def s1_long(world):
    for tenant in world.tenants:
        world.long_runs[tenant] = world.start(tenant, PY_WORKFLOW,
                                              hold_seconds=getattr(world, "long_hold",
                                                                   LONG_HOLD_SECONDS))
        world.note(f"{tenant}: long task run {world.long_runs[tenant][0]}")


@steps.then("each long task is running on an agent of the previous release")
def s1_long_running(world):
    def started():
        return all(world.marks(tenant).get(tag) for tenant, (_e, tag) in world.long_runs.items())

    assert _wait(300, started), "a long task did not start on an agent within 300 s"
    for tenant, (execution, tag) in world.long_runs.items():
        pods = [pod for pod, _mark in world.marks(tenant)[tag]]
        world.note(f"{tenant}: long task on {', '.join(pods)}; status {world.status(tenant, execution)}")
        assert world.status(tenant, execution) not in TERMINAL, f"the long task of {tenant} ended early"
    world.observed["long_started"] = time.time()


@steps.then("each schedule fired before the upgrade")
def s1_fired(world):
    def fired():
        return all(len(world.fires(tenant)) >= 2 for tenant in world.tenants)

    assert _wait(240, fired), "a schedule did not fire twice within 240 s"
    world.workload_ready = True


# --- Scenario 2: the upgrade, in order --------------------------------------------

def _ready_for_upgrade(world):
    if not world.workload_ready:
        raise AssertionError("the workload of the first scenario is not in place")


@steps.when("the operator backs up the database")
def s2_backup(world):
    _ready_for_upgrade(world)
    world.observed.setdefault("window_start", time.time())
    # A full stop runs the command of the Kubernetes how-to as it is written.
    size = world.backup(as_documented=getattr(world, "mode", "rolling") == "full-stop")
    world.note(f"backup: {size} bytes")
    world.step_done("backup")


@steps.when("the operator scales the compilers to zero and stops package uploads")
def s2_compilers_down(world):
    # The server has no switch that refuses uploads: the driver makes none
    # until the compilers of the new release run.
    world.scale_compilers(0)
    world.step_done("compilers to zero, uploads stopped")


@steps.when("the operator upgrades the servers one replica at a time to the build under test")
def s2_roll(world):
    world.start_probe()
    world.roll_servers()
    roll = world.observed["roll"]
    world.observed["long_status_after_roll"] = {
        tenant: world.status(tenant, execution) for tenant, (execution, _t) in world.long_runs.items()}
    world.note(f"server roll took {roll['ended'] - roll['started']:.0f} s; long tasks after it: "
               f"{world.observed['long_status_after_roll']}")
    if world.forward is not None:
        moves = [(before, after) for _at, before, after, _why in world.forward.history]
        world.note(f"API forward: {len(moves)} forward(s) so far, {moves[-4:]}; "
                   f"calls retried on the connection: {len(world.api_retries)}")
    world.step_done("servers")


@steps.when("the operator starts the compilers of the build under test")
def s2_compilers_up(world):
    if getattr(world, "mode", "rolling") == "full-stop":
        world.compilers_back()
    else:
        world.start_new_compilers()
    world.step_done("compilers of the new release")


# --- Scenario 2 of a full stop (CLOACINA-T-1368) ---------------------------------------

@steps.when("the operator stops package uploads and scales the servers and the compilers to zero")
def f2_stop(world):
    _ready_for_upgrade(world)
    world.observed["window_start"] = time.time()
    world.stop_everything()
    stop = world.observed["stop"]
    world.note(f"long tasks at the stop: {world.observed['long_status_at_stop']}; "
               f"servers gone after {stop['stopped_at'] - world.observed['down_start']:.0f} s "
               f"(kubectl wait: exit {stop['wait'][0]})")
    world.step_done("servers and compilers to zero, uploads stopped")


@steps.when("the operator upgrades the chart to the build under test with the values of the "
            "build under test")
def f2_helm(world):
    if upgrade_plan.before_first_rolling(world.previous.version):
        code, err = world.old_values_refused()
        world.observed["old_values"] = {"code": code, "err": err}
        world.note(f"the chart of the build under test with the previous values: exit {code}; "
                   f"{err.strip()[-300:]}")
    world.upgrade_chart_stopped()
    helm = world.observed["helm_full_stop"]
    world.note(f"helm upgrade took {helm['ended'] - helm['started']:.0f} s")
    world.step_done("chart of the build under test")


@steps.when("the operator waits for the first start of the build under test")
def f2_first_start(world):
    world.wait_first_start()
    first = world.observed["first_start"]
    world.observed["down_end"] = first["ready_at"]
    world.note(f"servers down for {first['ready_at'] - world.observed['down_start']:.0f} s; "
               f"first start: {len(first['lines']['moved'])} line(s) on the move of the global "
               f"tables, {len(first['lines']['migrated'])} on the tenant migrations")
    world.step_done("first start")


@steps.when("the operator gives each agent it runs a key of the role agent")
def f2_rekey(world):
    if world.agent_key_role == "agent":
        world.note("the agents have keys of the role agent already")
        return
    before = world.rekey_agents()
    world.observed["agents_before_rekey"] = before
    world.note(f"agents with a heartbeat on their {upgrade_plan.agent_key_role(world.previous.version)!r} "
               f"keys before the new keys: {before}")
    world.step_done("agent keys of the role agent")


@steps.then("the chart of the build under test refused the values of the previous release until "
            "they said where tenant tasks run")
def f2_old_values(world):
    if not upgrade_plan.before_first_rolling(world.previous.version):
        world.note(f"{world.previous.version} has the values of the build under test")
        return
    old = _need(world, "old_values", "the render of the previous values")
    assert old["code"] != 0, "the chart of the build under test rendered the previous values"
    assert "fleet.externalAgents" in old["err"], (
        f"the chart refused the previous values for another reason: {old['err'][-300:]}")


@steps.when("each team runs a short task on its agent of the previous release")
def s2_short(world):
    # After a full stop the agents connect again on their own back-off.
    _wait(300, lambda: all(any(t == tenant for t, _v in world.live_agents())
                           for tenant in world.tenants), every=5)
    world.observed["agents_before_roll"] = world.live_agents()
    runs = {tenant: world.start(tenant, PY_WORKFLOW, hold_seconds=SHORT_HOLD_SECONDS)
            for tenant in world.tenants}
    statuses = world.wait_ended([(t, e) for t, (e, _tag) in runs.items()], 600)
    pods = {tenant: [pod for pod, _m in world.marks(tenant).get(tag, [])]
            for tenant, (_e, tag) in runs.items()}
    world.observed["short_runs"] = {
        tenant: {"status": statuses[(tenant, execution)], "pods": pods[tenant]}
        for tenant, (execution, _tag) in runs.items()}
    world.note(f"short runs: {world.observed['short_runs']}")


@steps.when("the long tasks end")
def s2_long_end(world):
    pairs = [(tenant, execution) for tenant, (execution, _tag) in world.long_runs.items()]
    statuses = world.wait_ended(pairs, LONG_HOLD_SECONDS + 600)
    world.observed["long"] = {
        tenant: {"status": statuses[(tenant, execution)],
                 "tasks": world.tasks(tenant, execution),
                 "marks": [pod for pod, _m in world.marks(tenant).get(tag, [])]}
        for tenant, (execution, tag) in world.long_runs.items()}
    world.note("long tasks: " + "; ".join(
        f"{t}: {v['status']}, starts on {v['marks']}" for t, v in world.observed["long"].items()))


@steps.when("the previous release's cloacinactl lists runs and publishes a version")
def s2_old_ctl(world):
    listed = {}
    for tenant in world.tenants:
        code, out, err = world.ctl("execution", "list", "--limit", "5", key=world.keys[tenant],
                                   tenant=tenant, check=False)
        listed[tenant] = {"code": code, "out": out[-800:], "err": err[-800:]}
    tenant = world.tenants[0]
    # Written for the previous release: its agents may run it before they roll.
    archive = world.pack(world.stage_previous(PY_PACKAGE, version=LATE_VERSION))
    code, out, err = world.publish_archive(archive, tenant=tenant, key=world.keys[tenant])
    row = None
    if code == 0:
        row = world.wait_build_status(tenant, PY_PACKAGE, {"success", "failed"},
                                      key=world.keys[tenant], version=LATE_VERSION, timeout_s=900)
        _wait(120, lambda: (world.active_version(tenant, PY_PACKAGE, key=world.keys[tenant]) or {})
              .get("version") == LATE_VERSION, every=5)
    world.observed["old_ctl"] = {
        "listed": listed, "publish": {"code": code, "out": out[-800:], "err": err[-800:]},
        "row": row, "active": world.active_version(tenant, PY_PACKAGE, key=world.keys[tenant]),
        "tenant": tenant}


@steps.when("the operator upgrades the agents to the build under test")
def s2_agents(world):
    world.observed["agents_after_roll"] = world.roll_agents()
    world.step_done("agents")


@steps.when("the operator upgrades cloacinactl to the build under test")
def s2_ctl(world):
    world.cloacinactl = world.current.cloacinactl
    code, out, err = world.ctl("--version", check=False)
    world.note(f"cloacinactl now: {(out or err).strip()}")
    world.step_done("cloacinactl")
    world.observed["window_end"] = time.time()
    world.upgraded = True


@steps.then("the servers report the release of the build under test")
def s2_version(world):
    version = world.health_version()
    world.note(f"/health version: {version}")
    assert version == world.current.version, (
        f"the server reports {version}; the build under test is {world.current.version}")


@steps.then("every agent that runs is of the build under test")
def s2_agents_new(world):
    # A replaced agent keeps its last heartbeat in the roster for up to a
    # minute after its pod stops.
    _wait(150, lambda: all(v == world.current.version for _t, v in world.live_agents()))
    live = world.live_agents()
    world.note(f"live agents: {live}")
    wrong = [(t, v) for t, v in live if v != world.current.version]
    assert not wrong, f"agents of another release still have a heartbeat: {wrong}"


# --- Check 1: migrations ------------------------------------------------------------

def _schemas(world):
    return [row["s"] for row in world.rows(
        "SELECT table_schema AS s FROM information_schema.tables "
        "WHERE table_name = '__diesel_schema_migrations' ORDER BY 1")]


@steps.then("every schema has the newest migration of the build under test")
def c1_migrations(world):
    _need(world, "window_end", "the end of the upgrade")
    newest = world.newest_migration
    schemas = _schemas(world)
    world.note(f"schemas with migrations: {', '.join(schemas)}")
    for tenant in world.tenants:
        assert tenant in schemas, f"the schema of {tenant} has no migration table"
    behind = []
    for schema in schemas:
        rows = world.rows(f"SELECT version FROM {schema}.__diesel_schema_migrations "
                          f"WHERE version = '{newest}' OR version LIKE '{newest}%'")
        if not rows:
            behind.append(schema)
    assert not behind, f"schemas without migration {newest}: {behind}"


@steps.then("every schema records the release of the build under test")
def c1_release(world):
    _need(world, "window_end", "the end of the upgrade")
    found = {}
    for schema in _schemas(world):
        rows = world.rows(
            "SELECT 1 AS present FROM information_schema.tables "
            f"WHERE table_schema = '{schema}' AND table_name = 'cloacina_schema_release'")
        if rows:
            found[schema] = (world.rows(f"SELECT written_by FROM {schema}.cloacina_schema_release")
                             or [{}])[0].get("written_by")
    world.note(f"written_by: {found}")
    assert found, "no schema has the table cloacina_schema_release"
    wrong = {s: v for s, v in found.items() if v != world.current.version}
    assert not wrong, f"schemas that record another release than {world.current.version}: {wrong}"


@steps.then("no server replica of the build under test restarted")
def c1_restarts(world):
    _need(world, "window_end", "the end of the upgrade")
    pods = world.server_pods()
    world.note("server pods: " + ", ".join(f"{p['name']} restarts {p['restarts']}" for p in pods))
    assert len(pods) >= 2, f"{len(pods)} server replica(s) run"
    restarted = [p["name"] for p in pods if p["restarts"]]
    assert not restarted, f"replicas that restarted: {restarted}"


@steps.then("the first start moved the global tables to cloacina_global and checked the tenant "
            "migrations")
def c1_first_start(world):
    first = _need(world, "first_start", "the log of the first start")
    lines = first["lines"]
    for name in ("moved", "migrated"):
        for line in lines[name][:2]:
            world.note(f"{name}: {line[:300]}")
    tables = world.rows("SELECT count(*) AS n FROM information_schema.tables "
                        "WHERE table_schema = 'cloacina_global'")
    world.note(f"tables in cloacina_global: {(tables or [{}])[0].get('n')}")
    if upgrade_plan.before_first_rolling(world.previous.version):
        assert lines["moved"], ("no server pod logged the move of the global tables "
                                f"({upgrade_plan.FIRST_START['moved']!r})")
    assert lines["migrated"], ("no server pod logged the end of the tenant migrations "
                               f"({upgrade_plan.FIRST_START['migrated']!r})")
    assert (tables or [{}])[0].get("n"), "the schema cloacina_global holds no table"


# --- Check 2: the previous server during the roll -------------------------------------

@steps.then("each server replica of the previous release was ready until it was stopped")
def c2_ready(world):
    roll = _need(world, "roll", "the server roll")
    not_ready = []
    for stamp, pods in roll["samples"]:
        if isinstance(pods, str):
            continue
        for pod in pods:
            if pod["name"] in roll["old_pods"] and not pod["ready"] and not pod["deleting"]:
                not_ready.append(f"{pod['name']} at +{stamp - roll['started']:.0f} s")
    world.note(f"{len(roll['samples'])} samples of the server pods during the roll")
    assert not not_ready, f"a replica of the previous release was not ready while it ran: {not_ready[:10]}"


@steps.then("the server API answered on each probe during the roll")
def c2_probe(world):
    roll = _need(world, "roll", "the server roll")
    lines = world.probe_lines()
    world.stop_probe()
    count = upgrade_plan.probe_count(lines, roll["started"], roll["ended"])
    failed = upgrade_plan.probe_failures(lines, roll["started"], roll["ended"])
    allowed = upgrade_plan.allowed_probe_misses(world.previous.version)
    world.note(f"{count} probes during the roll, {len(failed)} not 200 "
               f"({allowed} allowed for the previous release, CLOACINA-T-1501)")
    assert count > 0, "the probe has no line from the roll"
    assert len(failed) <= allowed, f"the API did not answer 200: {failed[:10]}"


@steps.then("no server replica of the previous release logged an SQL error")
def c2_sql(world):
    roll = _need(world, "roll", "the server roll")
    found = []
    for pod, text in roll["logs"].items():
        found.extend(f"{pod}: {line[:300]}" for line in upgrade_plan.sql_errors(text))
    world.note(f"log lines read: {sum(len(t.splitlines()) for t in roll['logs'].values())}")
    assert not found, "SQL errors:\n" + "\n".join(found[:10])


# --- Check 3: the long task -------------------------------------------------------------

@steps.then("each long task was running when the last server replica of the previous release stopped")
def c3_in_flight(world):
    after = _need(world, "long_status_after_roll", "the status of the long tasks after the roll")
    ended = {t: s for t, s in after.items() if s in TERMINAL}
    if ended:
        raise CannotJudge(f"a long task ended before the roll did ({ended}): it was not in flight "
                          "across the roll; a slower roll needs a longer hold")


@steps.then("each long task was running when the servers stopped")
def c3_at_stop(world):
    at_stop = _need(world, "long_status_at_stop", "the status of the long tasks at the stop")
    ended = {t: s for t, s in at_stop.items() if s in TERMINAL}
    if ended:
        raise CannotJudge(f"a long task ended before the servers stopped ({ended}): it was not in "
                          "flight across the stop")
    first = world.observed.get("first_start") or {}
    if first:
        world.note(f"servers down for {first['ready_at'] - world.observed['down_start']:.0f} s; "
                   f"the long task holds {world.long_hold} s")


@steps.then("each long task completed")
def c3_completed(world):
    long = _need(world, "long", "the end of the long tasks")
    wrong = {t: v["status"] for t, v in long.items() if v["status"] != "Completed"}
    assert not wrong, f"long tasks that did not complete: {wrong}"


@steps.then("the server recorded one attempt of each long task")
def c3_attempt(world):
    long = _need(world, "long", "the end of the long tasks")
    wrong = []
    for tenant, value in long.items():
        tasks = value["tasks"]
        world.note(f"{tenant}: " + ", ".join(f"{t.get('task_name')} attempt {t.get('attempt')} "
                                             f"{t.get('status')}" for t in tasks))
        if len(tasks) != 1 or tasks[0].get("attempt") != 1:
            wrong.append(f"{tenant}: {len(tasks)} task row(s), attempts "
                         f"{[t.get('attempt') for t in tasks]}")
    assert not wrong, "; ".join(wrong)


@steps.then("the body of each long task started one time")
def c3_one_start(world):
    long = _need(world, "long", "the end of the long tasks")
    wrong = {t: v["marks"] for t, v in long.items() if len(v["marks"]) != 1}
    assert not wrong, f"long task bodies that did not start one time: {wrong}"


# --- Check 5: schedules -------------------------------------------------------------------

@steps.then("each schedule fired one time for each minute from before the backup to after the "
            "agents were upgraded")
def c5_fires(world):
    start = _need(world, "window_start", "the start of the upgrade") - 120
    end = _need(world, "window_end", "the end of the upgrade")
    start = max(start, world.observed.get("schedules_made", start) + 60)
    _wait(FIRE_LAG_SECONDS + 30, lambda: time.time() > end + FIRE_LAG_SECONDS, every=5)
    expected = upgrade_plan.minute_fires(start, end)
    wrong = []
    for tenant in world.tenants:
        fires = world.fires(tenant)
        times = [int(row["fired"]) for row in fires if row.get("fired") is not None]
        missing, doubled = upgrade_plan.judge_fires([t for t in times if start - 60 <= t <= end + 60],
                                                    expected)
        world.note(f"{tenant}: {len(expected)} minutes expected, {len(times)} fires recorded, "
                   f"missing {missing}, doubled {doubled}")
        if missing or doubled:
            wrong.append(f"{tenant}: missing {missing}, doubled {doubled}")
    assert not wrong, "; ".join(wrong)


@steps.then("each schedule fired one time for each minute before the stop, and after it as its "
            "catch-up policy says")
def c5_fires_across_stop(world):
    start = _need(world, "window_start", "the start of the upgrade") - 120
    end = _need(world, "window_end", "the end of the upgrade")
    down_start = _need(world, "down_start", "the stop of the servers")
    start = max(start, world.observed.get("schedules_made", start) + 60)
    _wait(FIRE_LAG_SECONDS + 30, lambda: time.time() > end + FIRE_LAG_SECONDS, every=5)
    wrong = []
    for tenant in world.tenants:
        policy = world.catchup_policy(tenant)
        # A Rust package listed as needing a new build is not loaded: its
        # schedule stays due and fires again only after a new build.
        row = _summary(world, tenant, RUST_PACKAGE) or {}
        listed = bool(row.get("needs_new_build"))
        times = [int(r["fired"]) for r in world.fires(tenant) if r.get("fired") is not None]
        window = [t for t in times if start - 60 <= t <= end + 60]
        if listed:
            # The minute just before the stop may not have fired yet.
            before = [t for t in window if t < down_start]
            missing, doubled = upgrade_plan.judge_fires(
                before, upgrade_plan.minute_fires(start, down_start - 61))
            after = sorted(t for t in times if t >= down_start)
            world.note(f"{tenant}: policy {policy}; the Rust package is listed as needing a new "
                       f"build; before the stop missing {missing}, doubled {doubled}; fires at or "
                       f"after the stop: {after}")
            if missing or doubled:
                wrong.append(f"{tenant}: before the stop missing {missing}, doubled {doubled}")
            continue
        missing, doubled, gap, resumed = upgrade_plan.judge_fires_across_stop(
            window, start, end, down_start, policy)
        world.note(f"{tenant}: policy {policy}; {len(window)} fires in the window; missing "
                   f"{missing}, doubled {doubled}, let go by the policy {gap}, fires again at "
                   f"{resumed}")
        if missing or doubled or resumed is None:
            wrong.append(f"{tenant}: missing {missing}, doubled {doubled}, fires again at {resumed}")
    assert not wrong, "; ".join(wrong)


# --- Check 6: agents of the previous release ---------------------------------------------------

@steps.then("the agents of the previous release kept their heartbeat with the new server")
def c6_heartbeat(world):
    live = _need(world, "agents_before_roll", "the roster after the server roll")
    world.note(f"live agents after the server roll: {live}")
    missing = [tenant for tenant in world.tenants
               if not any(t == tenant and v == world.previous.version for t, v in live)]
    assert not missing, (f"teams with no agent of {world.previous.version} with a heartbeat "
                         f"after the server roll: {missing}")


@steps.then("the short task of each team completed on an agent of the previous release")
def c6_short(world):
    runs = _need(world, "short_runs", "the short tasks")
    wrong = {t: v for t, v in runs.items() if v["status"] != "Completed" or len(v["pods"]) != 1}
    assert not wrong, f"short tasks that did not complete one time: {wrong}"


# --- Check 7: packages of the previous release --------------------------------------------------

def _summary(world, tenant, package):
    code, body = world.api("GET", f"/v1/tenants/{tenant}/workflows", key=world.keys[tenant],
                           expect=None)
    items = body.get("items", []) if code == 200 and isinstance(body, dict) else []
    rows = [item for item in items if item.get("package_name") == package]
    return rows[0] if rows else None


@steps.then("the Rust package of each team loads the plugin interface of the build under test, "
            "or is listed as needing a new build")
def c7_interface(world):
    _need(world, "window_end", "the end of the upgrade")

    def settled():
        rows = {tenant: _summary(world, tenant, RUST_PACKAGE) for tenant in world.tenants}
        done = all(row and (row.get("needs_new_build") or
                            row.get("plugin_interface_version") == world.plugin_interface)
                   for row in rows.values())
        return rows if done else None

    rows = _wait(INTERFACE_WAIT_SECONDS, settled, every=15) or {
        tenant: _summary(world, tenant, RUST_PACKAGE) for tenant in world.tenants}
    listed = {}
    for tenant, row in rows.items():
        row = row or {}
        world.note(f"{tenant}: plugin interface {row.get('plugin_interface_version')} "
                   f"(build under test {world.plugin_interface}); "
                   f"needs a new build: {row.get('needs_new_build')}")
        listed[tenant] = bool(row.get("needs_new_build"))
        assert row.get("needs_new_build") or \
            row.get("plugin_interface_version") == world.plugin_interface, (
                f"{tenant}: the Rust package is neither on interface {world.plugin_interface} "
                f"nor listed as needing a new build: {row}")
    world.observed["rust_listed"] = listed


@steps.then("the Rust package of each team runs on its schedule after the upgrade, unless it is listed")
def c7_rust_runs(world):
    end = _need(world, "window_end", "the end of the upgrade")
    listed = world.observed.get("rust_listed")
    if listed is None:
        raise CannotJudge("the step before did not settle whether the Rust package is listed")

    def ran():
        return all(listed[tenant] or any(row.get("status") == "Completed" and int(row["fired"]) > end
                                         for row in world.fires(tenant))
                   for tenant in world.tenants)

    _wait(300, ran, every=15)
    for tenant in world.tenants:
        after = [row for row in world.fires(tenant) if int(row["fired"]) > end]
        world.note(f"{tenant}: fires after the upgrade: "
                   + ", ".join(f"{row['fired']} {row.get('status')}" for row in after))
        if listed[tenant]:
            continue
        assert any(row.get("status") == "Completed" for row in after), (
            f"{tenant}: no scheduled run of the Rust package completed after the upgrade")


@steps.then("the Python package of each team runs after the upgrade")
def c7_python(world):
    _need(world, "window_end", "the end of the upgrade")
    runs = {tenant: world.start(tenant, PY_WORKFLOW, hold_seconds=1) for tenant in world.tenants}
    statuses = world.wait_ended([(t, e) for t, (e, _tag) in runs.items()], 600)
    world.note(f"Python runs: {statuses}")
    wrong = {k: v for k, v in statuses.items() if v != "Completed"}
    assert not wrong, f"Python runs that did not complete: {wrong}"


# --- Check 8: the previous release's cloacinactl ------------------------------------------------

@steps.then("the previous release's cloacinactl listed the runs of each team")
def c8_list(world):
    old = _need(world, "old_ctl", "what the previous cloacinactl did")
    wrong = {t: v for t, v in old["listed"].items() if v["code"] != 0}
    for tenant, value in old["listed"].items():
        world.note(f"{tenant}: exit {value['code']}; stderr: {value['err'].strip()[:200]}")
    assert not wrong, f"`execution list` of the previous cloacinactl failed: {wrong}"


@steps.then("the version that the previous release's cloacinactl published came into service")
def c8_publish(world):
    old = _need(world, "old_ctl", "what the previous cloacinactl did")
    publish = old["publish"]
    world.note(f"upload exit {publish['code']}; build {(old['row'] or {}).get('build_status')}; "
               f"in service {(old['active'] or {}).get('version')}")
    assert publish["code"] == 0, f"the upload failed: {publish['err'] or publish['out']}"
    assert (old["row"] or {}).get("build_status") == "success", (
        f"the build failed: {builds.error_text((old['row'] or {}).get('build_error'))}")
    assert (old["active"] or {}).get("version") == LATE_VERSION, (
        f"{LATE_VERSION} is not in service: {old['active']}")


# --- Check 9: a run started after the upgrade ----------------------------------------------------

@steps.when("each team starts its Python job and its Rust job by hand")
def c9_start(world):
    _need(world, "window_end", "the end of the upgrade")
    world.scratch["after"] = {
        tenant: {"python": world.start(tenant, PY_WORKFLOW, hold_seconds=5)[0],
                 "rust": world.start(tenant, RUST_WORKFLOW)[0]}
        for tenant in world.tenants}


@steps.then("each Python run completes")
def c9_python(world):
    runs = world.scratch["after"]
    statuses = world.wait_ended([(t, r["python"]) for t, r in runs.items()], 600)
    world.note(f"Python: {statuses}")
    wrong = {k: v for k, v in statuses.items() if v != "Completed"}
    assert not wrong, f"Python runs that did not complete: {wrong}"


@steps.then("each Rust run completes, unless its package is listed as needing a new build")
def c9_rust(world):
    runs = world.scratch["after"]
    listed = world.observed.get("rust_listed") or {}
    statuses = world.wait_ended([(t, r["rust"]) for t, r in runs.items()], 600)
    world.note(f"Rust: {statuses}; listed: {listed}")
    wrong = {k: v for k, v in statuses.items() if v != "Completed" and not listed.get(k[0])}
    assert not wrong, f"Rust runs that did not complete: {wrong}"
