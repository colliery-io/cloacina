"""Step definitions of the chapter "Reactors" (CLOACINA-T-1393).

Each team runs one reactor on its own agents, fed by its topic of the
standing Redpanda broker and by a polling accumulator. Each scenario sends
events with ids of its own and looks for them in the reactor's firings; one
asks the disturbance schedule's runner (CLOACINA-T-1109) to kill the owner
agent of a reactor now.

Channels that are not the public API, said where they are used:

- a produced event: `rpk topic produce` in the broker's pod;
- the committed offsets: `rpk group describe` in the broker's pod;
- the firings: the marks the reactor's graph prints, read from the agent
  pods' logs, and the stored firings of the tenant in Postgres, read with the
  queries of the chapter's checker rules.

A chapter's steps file names its chapter and its feature files; see
`chapters.py`.
"""

from __future__ import annotations

import json
import subprocess
import time
import uuid
from pathlib import Path

from .gherkin import StepRegistry
from .suite import disturb, redpanda, workload
from .suite.rules import reactors as rules

steps = StepRegistry()

CHAPTER = "reactors"
FEATURES = ("features/reactors/reactors.feature",)

TEAMS = {"A": "team_a", "B": "team_b", "C": "team_c"}
FIVE_MINUTES = 300


def _wait(seconds, check, every=10):
    """Call `check` until it gives something true, for at most `seconds`."""
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() >= deadline:
            return value
        time.sleep(every)


def _runner(world):
    """The runner of the disturbance schedule, on the suite's own cluster."""
    runner = world.scratch.get("runner")
    if runner is None:
        report_dir = Path(world.root) / "bdd-standing-report"
        hostdir = Path(world.kubeconfig).parent
        runner = disturb.Runner(
            # Refuses any kubeconfig but the suite's own.
            disturb.Kube(str(world.kubeconfig)),
            disturb.Api(world.base_url),
            dict(world.keys),
            disturb.Record(str(report_dir / "disturbances.jsonl"),
                           str(report_dir / "disturbance-log.jsonl")),
            stop_path=str(hostdir / "disturb.stop"),
            lock_path=str(hostdir / "disturb.lock"),
            out=world.note,
        )
        world.scratch["runner"] = runner
    return runner


def _reactor(world, tenant):
    """The tenant's reactor in the reactor list, or None."""
    code, body = world.api("GET", "/v1/health/reactors", key=world.keys[tenant], expect=None)
    if code != 200 or not isinstance(body, dict):
        return None
    return next((r for r in body.get("items") or [] if r.get("name") == workload.REACTOR), None)


def _rows(world, sql):
    raw = world.psql(f"SELECT coalesce(json_agg(q), '[]'::json) FROM ({sql}) q")
    try:
        return json.loads(raw) if raw else []
    except ValueError:
        raise AssertionError(f"the query did not answer with JSON: {raw[:200]}")


def _fired(world, tenant):
    """The ids in the tenant's firings: its stored firings, and the marks in
    the logs of its running agent pods."""
    found = set(rules.stored_ids(_rows(world, rules.FIRINGS_SQL.replace("{schema}", tenant))))
    proc = world.kubectl("logs", "-n", workload.agent_namespace(tenant), "-l", workload.AGENT_SELECTOR,
                         "--tail=-1", "--since=1h", check=False)
    lines = [{"text": line} for line in (proc.stdout or "").splitlines()]
    found |= set(rules.marked_ids(lines)[0])
    return found


def _group(world, tenant):
    proc = world.kubectl(*redpanda.describe_group_args(world.ns, tenant), check=False)
    return redpanda.parse_group(proc.stdout) if proc.returncode == 0 else []


def _inject(world, tenant):
    ident = workload.event_id(tenant, "i", time.time(), uuid.uuid4().int % 100000)
    code, body = world.api("POST", f"/v1/health/accumulators/{workload.REACTOR_EVENTS}/inject",
                           key=world.keys[tenant], body={"event": {"id": ident, "kind": "i"}},
                           expect=None)
    assert code in (200, 201, 202), f"the inject of {tenant} answered {code}: {str(body)[:200]}"
    world.note(f"{tenant}: injected {ident}, delivered {(body or {}).get('delivered')}")
    return ident


# --- Background ---------------------------------------------------------------

@steps.given("the standing workload runs for team A, team B and team C")
def bg_workload(world):
    world.ensure_workload()


@steps.given("the reactor package of each team is in service")
def bg_package(world):
    for tenant in world.tenants:
        active = world.active_version(tenant, workload.REACTOR_PACKAGE, key=world.keys[tenant])
        assert active is not None and active.get("build_status") == "success", (
            f"{tenant}: {workload.REACTOR_PACKAGE} is not in service: {active}")


# --- Scenario 1 ---------------------------------------------------------------

@steps.then("the reactor of each team has an owner agent of that team")
def owners(world):
    roster = world.api("GET", "/v1/agents", key=world.bootstrap_key, expect=(200,))[1]
    agents = {a.get("agent_id"): a.get("tenant_id") for a in (roster or {}).get("items", [])}
    for tenant in world.tenants:
        item = _wait(FIVE_MINUTES, lambda t=tenant: (_reactor(world, t) or {}).get("owner_agent_id")
                     and _reactor(world, t))
        assert item, f"{tenant}: the reactor has no owner agent"
        owner = item["owner_agent_id"]
        world.note(f"{tenant}: owner {owner} at epoch {item.get('epoch')}, health {item.get('health')}")
        assert agents.get(owner) in (None, tenant), f"{tenant}: the owner {owner} is an agent of {agents[owner]}"


@steps.then("the consumer group of each team's reactor reads that team's topic")
def reads_topic(world):
    for tenant in world.tenants:
        rows = _wait(2 * FIVE_MINUTES, lambda t=tenant: [r for r in _group(world, t)
                                                         if r.get("topic") == workload.reactor_topic(t)])
        assert rows, f"{tenant}: the group {workload.reactor_group(tenant)} reads no partition of its topic"
        world.note(f"{tenant}: " + ", ".join(f"partition {r['partition']} committed {r['committed']}"
                                             for r in rows))


# --- Scenario 2 ---------------------------------------------------------------

@steps.when(r"team (A|B|C) produces an event to its topic")
def produce(world, team):
    tenant = TEAMS[team]
    ident = workload.event_id(tenant, "k", time.time(), uuid.uuid4().int % 100000)
    args = ["kubectl", "exec", "-i", "-n", world.ns, f"deploy/{workload.REDPANDA}", "--",
            "rpk", "topic", "produce", workload.reactor_topic(tenant), "-X",
            f"brokers={redpanda.LOCAL_BROKER}"]
    proc = subprocess.run(args, input=json.dumps({"id": ident, "kind": "k"}) + "\n",
                          env=world._kube_env(), text=True, capture_output=True, check=False)
    assert proc.returncode == 0, f"the produce to {tenant}'s topic failed: {proc.stderr[-300:]}"
    world.note(f"{tenant}: produced {ident}: {proc.stdout.strip()[-200:]}")
    world.scratch.setdefault("ids", []).append((tenant, ident))


@steps.when(r"team (A|B|C) injects an event through the API")
def inject(world, team):
    tenant = TEAMS[team]
    world.scratch.setdefault("ids", []).append((tenant, _inject(world, tenant)))


@steps.then(r"(?:both events are|the injected event is) in a firing of team (A|B|C)'s reactor "
            r"within five minutes")
def in_a_firing(world, team):
    tenant = TEAMS[team]
    wanted = {ident for t, ident in world.scratch.get("ids", []) if t == tenant}
    assert wanted, "no event was sent in this scenario"
    _wait(FIVE_MINUTES, lambda: not (wanted - _fired(world, tenant)), every=15)
    left = sorted(wanted - _fired(world, tenant))
    assert not left, f"{tenant}: in no firing after five minutes: {', '.join(left)}"


@steps.then(r"no produced event of team (A|B|C) below the committed offset is missing from a "
            r"stored firing")
def committed_offsets(world, team):
    tenant = TEAMS[team]
    group = _group(world, tenant)
    stored = rules.stored_ids(_rows(world, rules.FIRINGS_SQL.replace("{schema}", tenant)))
    committed = {r["partition"]: r["committed"] for r in group
                 if r.get("topic") == workload.reactor_topic(tenant) and r.get("committed") is not None}
    world.note(f"{tenant}: committed {committed}; {len(stored)} ids in stored firings")
    actions = world.driver_actions(tenant, runs=12)
    missing = []
    for record in actions:
        if record.get("action") != workload.REACTOR_PRODUCE_ACTION:
            continue
        for event in record.get("events") or []:
            mark = committed.get(event.get("partition"))
            if mark is not None and event.get("offset") is not None and event["offset"] < mark \
                    and event.get("id") not in stored:
                missing.append(f"{event.get('id')} (partition {event.get('partition')} offset "
                               f"{event.get('offset')}, committed {mark})")
    assert not missing, "below the committed offset and in no stored firing: " + "; ".join(missing)


# --- Scenario 3 ---------------------------------------------------------------

@steps.given(r"the reactor of team (A|B|C) has an owner agent")
def has_owner(world, team):
    tenant = TEAMS[team]
    item = _wait(FIVE_MINUTES, lambda: (_reactor(world, tenant) or {}).get("owner_agent_id")
                 and _reactor(world, tenant))
    assert item, f"{tenant}: the reactor has no owner agent"
    world.scratch["owner"] = (item["owner_agent_id"], int(item.get("epoch") or 0))
    world.note(f"{tenant}: owner {item['owner_agent_id']} at epoch {item.get('epoch')}")


@steps.when(r"the owner agent of team (A|B|C)'s reactor is killed with no time to stop")
def kill_owner(world, team):
    tenant = TEAMS[team]
    entry = _runner(world).run_now("kill_agent", tenant=tenant, mode="force", owner=True)
    assert entry is not None, ("nothing was done (another disturbance holds the lock, or the owner "
                               "was gone); see bdd-standing-report/disturbance-log.jsonl")
    world.note(f"kill of the owner: {entry.get('id')}, pod {entry.get('pod')}, {entry.get('outcome')}")


@steps.then(r"the reactor of team (A|B|C) has another owner at a higher epoch")
def moved(world, team):
    tenant = TEAMS[team]
    owner, epoch = world.scratch["owner"]

    def moved_on():
        item = _reactor(world, tenant) or {}
        return (item.get("owner_agent_id") not in (None, owner)
                and int(item.get("epoch") or 0) > epoch and item)

    item = _wait(FIVE_MINUTES, moved_on)
    assert item, f"{tenant}: the reactor did not move from {owner} at epoch {epoch}"
    world.note(f"{tenant}: owner {item['owner_agent_id']} at epoch {item.get('epoch')}")
