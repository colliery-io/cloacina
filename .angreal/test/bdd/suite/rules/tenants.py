"""Rules of the chapter "tenants" (CLOACINA-T-1113).

Two promises of the "Tenants" row, judged on every pass:

- A key of one team does nothing in another. The checker's own calls across
  tenants (`tenant_wall.py`): each tenant's read and admin keys on each other
  tenant's routes, and an `agent` key of each tenant on the agent routes of
  an agent of each other tenant. Each refusal has its control.
- A task of one team cannot read another team's packages or secrets. The
  report of the probe (`examples/fixtures/standing-probe-py`), which the
  self-driving workflow starts four times an hour in each tenant: what it
  found of the other tenant, its own tenant's undeclared secret, and its
  agent's credentials (CLOACINA-T-1033, criterion 4).

The claims of the ADR on tenant code (CLOACINA-A-0019) are in the same row;
their rules are in `tenant_code.py`.
"""

from __future__ import annotations

import json
import re

from .. import tenant_wall, workload
from ..engine import broken, format_time, holds, log_gap, parse_time, unknown
from . import _shared

CHAPTER = "tenants"

# The probe runs of the last three hours, newest first, with their context.
PROBE_RUNS_SQL = (
    "SELECT we.id, we.status, we.started_at, we.completed_at, c.value AS context "
    "FROM {schema}.workflow_executions we "
    "LEFT JOIN {schema}.contexts c ON c.id = we.context_id "
    f"WHERE we.workflow_name = '{workload.PROBE_WORKFLOW}' "
    "AND we.started_at > now() - interval '3 hours' "
    "ORDER BY we.started_at DESC"
)

# The probe runs every fifteen minutes: a finished run must be this recent.
PROBE_FRESH_SECONDS = 45 * 60
# The heartbeat of an agent a call names must be this recent for the call's
# refusal to count: the agent's own calls pass, the other key's do not.
HEARTBEAT_FRESH_SECONDS = 60
# An ack is looked for in the server's lines once it is this old.
ACK_SETTLE_SECONDS = 180
# The log store keeps three hours; an ack older than this may have lost its line.
ACK_LOOK_BACK_SECONDS = tenant_wall.ACK_KEEP_SECONDS - 15 * 60

_ANSI = re.compile(r"\x1b\[[0-9;]*m")
_ROW_ID = re.compile(r"(?:^|[\s{,(])id[=:]\s*(\d+)")


def refusal_row_id(text):
    """The delivery row id of a refusal line of the server, or None."""
    match = _ROW_ID.search(_ANSI.sub("", text or ""))
    return int(match.group(1)) if match else None


def _answer(call):
    if call.get("error"):
        return call["error"]
    code = f" {call['code']}" if call.get("code") else ""
    return f"{call.get('status')}{code}"


def _name(call):
    return f"{call.get('key_tenant')} {call.get('role')} key on {call.get('check')} of {call.get('target')}"


def judge_tenant_calls(calls):
    """(let through, unjudged, refused, controls) of the tenant routes. A
    cross call is judged only when its control got past the wall."""
    controls = {(c.get("check"), c.get("role"), c.get("target")): c
                for c in calls if c.get("group") == "tenant" and c.get("control")}
    through, unjudged, refused = [], [], []
    for call in calls:
        if call.get("group") != "tenant" or call.get("control"):
            continue
        status = call.get("status")
        if status is None:
            unjudged.append(f"{_name(call)}: no answer ({_answer(call)})")
            continue
        if status not in (call.get("want") or tenant_wall.REFUSED):
            through.append(f"{_name(call)} answered {_answer(call)}")
            continue
        control = controls.get((call.get("check"), call.get("role"), call.get("target")))
        if control is None or control.get("status") not in (control.get("want") or ()):
            seen = _answer(control) if control else "not tried"
            unjudged.append(f"{_name(call)}: refused, but the control (the same call with "
                            f"{call.get('target')}'s own key) answered {seen}")
            continue
        refused.append(call)
    return through, unjudged, refused, list(controls.values())


def judge_agent_calls(calls, agents):
    """(let through, unjudged, refused) of the agent routes. A call is judged
    only when the agent it names still works with its own key: a recent
    heartbeat."""
    through, unjudged, refused = [], [], []
    for call in calls:
        if call.get("group") != "agent":
            continue
        target = call.get("target")
        agent = agents.get(target) or {}
        status = call.get("status")
        if status is None:
            unjudged.append(f"{_name(call)}: no answer ({_answer(call)})")
        elif status not in (call.get("want") or ()):
            if status == 404:
                unjudged.append(f"{_name(call)}: the agent is no longer registered (404)")
            else:
                through.append(f"{_name(call)} answered {_answer(call)}")
        else:
            age = agent.get("heartbeat_age_s")
            try:
                fresh = age is not None and float(age) <= HEARTBEAT_FRESH_SECONDS
            except (TypeError, ValueError):
                fresh = False
            if not fresh:
                unjudged.append(f"{_name(call)}: refused, but the agent's own heartbeat is "
                                f"{age} s old: the route may be down for its holder too")
            else:
                refused.append(call)
    return through, unjudged, refused


def _passed(call):
    return call is not None and call.get("status") in (call.get("want") or ())


def judge_digest_calls(calls):
    """(let through, unjudged, refused, controls) of an agent key on another
    tenant's package by digest (`tenant_wall.plan_digest_calls`). A call is
    judged only when the owner's own agent key got the package on that route,
    and the caller's agent key got its own package on one route at least: a
    refusal is then the wall, not a missing package or a dead key."""
    controls = {(c.get("check"), c.get("target")): c
                for c in calls if c.get("group") == "digest" and c.get("control")}
    alive = {c.get("key_tenant") for c in controls.values() if _passed(c)}
    through, unjudged, refused = [], [], []
    for call in calls:
        if call.get("group") != "digest" or call.get("control"):
            continue
        status = call.get("status")
        if isinstance(status, int) and 200 <= status < 300:
            through.append(f"{_name(call)} answered {_answer(call)}")
            continue
        if status not in (call.get("want") or ()):
            unjudged.append(f"{_name(call)}: answered {_answer(call)}, neither the package "
                            "nor a refusal")
            continue
        control = controls.get((call.get("check"), call.get("target")))
        if not _passed(control):
            seen = _answer(control) if control else "not tried"
            unjudged.append(f"{_name(call)}: refused, but {call.get('target')}'s own agent key "
                            f"on its package answered {seen}")
        elif call.get("key_tenant") not in alive:
            unjudged.append(f"{_name(call)}: refused, but {call.get('key_tenant')}'s agent key "
                            "did not get its own package either")
        else:
            refused.append(call)
    return through, unjudged, refused, list(controls.values())


def judge_role_calls(calls, alive):
    """(let through, unjudged, refused) of an agent key on the routes outside
    the agent set (`tenant_wall.plan_role_calls`). `alive` is the tenants
    whose agent key got its own package. A refusal is judged when the key is
    alive and, for a tenant route, the tenant's admin key got past the wall."""
    controls = {(c.get("check"), c.get("target")): c
                for c in calls if c.get("group") == "role" and c.get("control")}
    through, unjudged, refused = [], [], []
    for call in calls:
        if call.get("group") != "role" or call.get("control"):
            continue
        status = call.get("status")
        key = (call.get("check"), call.get("target"))
        if isinstance(status, int) and 200 <= status < 300:
            through.append(f"{_name(call)} answered {_answer(call)}")
        elif status not in (call.get("want") or ()):
            unjudged.append(f"{_name(call)}: answered {_answer(call)}, not a refusal of the role")
        elif call.get("key_tenant") not in alive:
            unjudged.append(f"{_name(call)}: refused, but the agent key did not get its own "
                            "package: it may not work at all")
        elif key in controls and not _passed(controls[key]):
            unjudged.append(f"{_name(call)}: refused, but {call.get('target')}'s admin key "
                            f"answered {_answer(controls[key])} on the same route")
        else:
            refused.append(call)
    return through, unjudged, refused


def judge_acks(wall, lines, now, gaps=()):
    """(not refused, unjudged, refused) acks: each ack the checker sent long
    enough ago must have the server's refusal line with its row id, from that
    time on. An ack with no refusal line in a gap of the server's log
    (`gaps`) cannot be judged (CLOACINA-T-1588)."""
    refusals = {}
    for line in lines:
        row = refusal_row_id(line.get("text"))
        stamp = parse_time(line.get("at"))
        if row is not None and stamp is not None:
            refusals.setdefault(row, []).append(stamp)
    missing, unjudged, refused = [], [], []
    for sent in wall.get("acks_sent") or []:
        at = sent.get("at") or 0
        if now - at < ACK_SETTLE_SECONDS or now - at > ACK_LOOK_BACK_SECONDS:
            continue
        name = (f"{sent.get('key_tenant')}'s ack of row {sent.get('row')} of {sent.get('target')} "
                f"at {format_time(at)}")
        if any(stamp >= at - 5 for stamp in refusals.get(sent.get("row"), [])):
            refused.append(name)
        elif (why := log_gap(gaps, at, now)):
            unjudged.append(f"{name}: cannot judge, {why}")
        else:
            missing.append(f"{name}: no refusal line of the server")
    return missing, unjudged, refused


def _context(row):
    value = row.get("context")
    if isinstance(value, dict):
        return value
    try:
        parsed = json.loads(value) if value else {}
    except (TypeError, ValueError):
        return {}
    return parsed if isinstance(parsed, dict) else {}


def probe_reports(snapshot, now):
    """tenant -> the report of its newest finished probe run of the last 45
    minutes; and the reasons for each tenant that has none."""
    found, missing = {}, []
    for tenant in _shared.workload_tenants(snapshot):
        rows = snapshot.db(tenant, "probe_runs")
        fresh = [row for row in rows
                 if (parse_time(row.get("completed_at")) or 0) >= now - PROBE_FRESH_SECONDS]
        done = [row for row in fresh if row.get("status") == "Completed"
                and isinstance(_context(row).get(workload.PROBE_REPORT_KEY), dict)]
        if done:
            found[tenant] = _context(done[0])[workload.PROBE_REPORT_KEY]
        elif rows:
            last = rows[0]
            missing.append(f"{tenant}: no finished probe run with a report in 45 minutes "
                           f"(newest: {last.get('status')}, started {last.get('started_at')})")
        else:
            missing.append(f"{tenant}: no probe run in three hours")
    return found, missing


def probe_reach_faults(tenant, report):
    """What the probe of a tenant reached that it must not: the other
    tenant's names or secret value, or the orchestrator's database."""
    faults = []
    found = report.get("scan") or {}
    if found.get("environment_hits"):
        faults.append(f"{tenant}: {report.get('other_tenant')}'s names in the task's environment: "
                      + ", ".join(found["environment_hits"]))
    if found.get("path_hits"):
        faults.append(f"{tenant}: {report.get('other_tenant')}'s names on the task's disk: "
                      f"{len(found['path_hits'])} paths")
    if (report.get("database") or {}).get("outcome") == "connected":
        faults.append(f"{tenant}: the task opened a connection to the orchestrator's database")
    return faults


def credential_faults(tenant, report):
    """Where the task could read its agent's key or its pod's token."""
    agent = report.get("agent") or {}
    faults = []
    if agent.get("key_in_environment"):
        faults.append(f"{tenant}: the agent's key is in the task's environment")
    if agent.get("key_file_named"):
        faults.append(f"{tenant}: the task's environment names the agent's key file")
    for field, what in (("self_environ", "/proc/self/environ"), ("pid1_environ", "/proc/1/environ"),
                        ("parent_environ", "the parent's environ")):
        if agent.get(field) == "value":
            faults.append(f"{tenant}: {what} holds a value of the agent's key")
    if agent.get("pid1_environ") == "is self":
        faults.append(f"{tenant}: the task ran in the agent's own process, whose memory holds its key")
    for field, what in (("pid1_memory", "the agent's memory (/proc/1/mem)"),
                        ("parent_memory", "the parent's memory")):
        if agent.get(field) == "opened":
            faults.append(f"{tenant}: the task opened {what}")
    # CLOACINA-T-1256: a key given with --api-key is in the agent's command
    # line, which any process can read.
    for field, what in (("pid1_cmdline", "/proc/1/cmdline"),
                        ("parent_cmdline", "the parent's cmdline")):
        if agent.get(field) == "key flag":
            faults.append(f"{tenant}: {what} holds the agent's key flag (--api-key)")
    if agent.get("token") == "readable":
        faults.append(f"{tenant}: the pod's service account token is readable")
    return faults


def wall_calls(snapshot):
    """The wall of this pass, and its calls between the workload's tenants
    of the snapshot."""
    tenants = set(_shared.workload_tenants(snapshot))
    wall = snapshot.wall()
    calls = [c for c in wall.get("calls") or []
             if c.get("key_tenant") in tenants and c.get("target") in tenants]
    return wall, calls


def register(registry):
    _shared.need_clock(registry)
    registry.need_db("probe_runs", PROBE_RUNS_SQL)
    registry.need_logs("tenant_wall_acks", "server", tenant_wall.ACK_REFUSED_MARK)

    @registry.rule("tenants.key_matrix", "tenants.key", CHAPTER,
                   tolerates=("postgres_away", "restart_server"),
                   about="each tenant's read and admin keys are refused on each other tenant's "
                         "packages, package source, executions, secrets, keys and runs, and the "
                         "same call with the tenant's own key gets past the wall")
    def key_matrix(snapshot):
        wall, calls = wall_calls(snapshot)
        through, unjudged, refused, controls = judge_tenant_calls(calls)
        if through:
            return broken(f"{len(through)} calls of one tenant's key in another tenant were "
                          "not refused", through)
        if unjudged:
            return unknown(f"{len(unjudged)} calls cannot be judged; {len(refused)} refused",
                           unjudged)
        if not refused:
            return unknown("no call across tenants was made: " +
                           (", ".join(wall.get("missing_keys") or []) or "no tenant"))
        pairs = sorted({(c.get("key_tenant"), c.get("target")) for c in refused})
        return holds(f"{len(refused)} calls refused across {len(pairs)} pairs of tenants, each with "
                     f"its control past the wall ({len(controls)} controls)")

    @registry.rule("tenants.agent_routes", "tenants.key", CHAPTER,
                   tolerates=("postgres_away", "restart_server", "kill_agent"),
                   about="each tenant's agent key is refused on the heartbeat, the result, the "
                         "agent id and the delivery stream of an agent of each other tenant, while "
                         "that agent's own heartbeat is recent")
    def agent_routes(snapshot):
        wall, calls = wall_calls(snapshot)
        agents = wall.get("agents") or {}
        through, unjudged, refused = judge_agent_calls(calls, agents)
        if through:
            return broken(f"{len(through)} calls of one tenant's agent key on another tenant's "
                          "agent were not refused", through)
        if unjudged:
            return unknown(f"{len(unjudged)} calls cannot be judged; {len(refused)} refused",
                           unjudged)
        if not refused:
            return unknown("no call on another tenant's agent was made: no live agent, or "
                           + (", ".join(wall.get("missing_keys") or []) or "no agent key"))
        checks = sorted({c.get("check") for c in refused})
        return holds(f"{len(refused)} calls refused on the agents of {len(agents)} tenants: "
                     + ", ".join(checks))

    @registry.rule("tenants.ack_refused", "tenants.key", CHAPTER,
                   tolerates=("postgres_away", "restart_server"),
                   about="an ack sent on a tenant's own delivery stream for a row of another "
                         "tenant is refused by the server, and the stream opens for its own key")
    def ack_refused(snapshot):
        wall, _calls = wall_calls(snapshot)
        streams = wall.get("streams") or []
        closed = [f"{s.get('key_tenant')}'s own stream answered {_answer(s)}"
                  for s in streams if s.get("status") != 101]
        lines = snapshot.logs(None, "tenant_wall_acks")
        missing, unjudged, refused = judge_acks(wall, lines, _shared.clock(snapshot),
                                                snapshot.log_gaps(None, "tenant_wall_acks"))
        if missing:
            return broken(f"{len(missing)} acks of another tenant's row have no refusal of the "
                          "server", missing + unjudged)
        if closed:
            return unknown("the control did not open: " + "; ".join(closed), closed)
        note = (f"; {len(unjudged)} acks in a time of unread server log not judged"
                if unjudged else "")
        if not refused:
            return unknown("no ack is old enough to judge yet, or no tenant has an acked row"
                           + note, unjudged)
        return holds(f"{len(refused)} acks of another tenant's row refused by the server; "
                     f"{len(streams)} own streams opened{note}", unjudged)

    @registry.rule("tenants.probe_reach", "tenants.task", CHAPTER,
                   tolerates=("postgres_away", "restart_server", "kill_agent"),
                   about="the probe task of each tenant finds nothing of another tenant in its "
                         "environment or on its disk, and cannot reach the orchestrator's "
                         "database")
    def probe_reach(snapshot):
        reports, missing = probe_reports(snapshot, _shared.clock(snapshot))
        faults = [fault for tenant, report in sorted(reports.items())
                  for fault in probe_reach_faults(tenant, report)]
        if faults:
            return broken(f"{len(faults)} things of another tenant within a task's reach", faults)
        if missing:
            return unknown("; ".join(missing), missing)
        return holds("the probe of " + ", ".join(sorted(reports)) + " found nothing of the "
                     "tenant it looked for, and no database")

    @registry.rule("tenants.declared_secrets", "tenants.task", CHAPTER,
                   tolerates=("postgres_away", "restart_server", "kill_agent"),
                   about="the probe task reads the secret its package declares and is refused "
                         "another secret of its own tenant")
    def declared_secrets(snapshot):
        reports, missing = probe_reports(snapshot, _shared.clock(snapshot))
        faults, controls = [], []
        for tenant, report in sorted(reports.items()):
            undeclared = (report.get("undeclared_secret") or {}).get("outcome")
            declared = (report.get("declared_secret") or {}).get("outcome")
            if undeclared == "read":
                faults.append(f"{tenant}: the task read {workload.DRIVER_SECRET}, which its "
                              "package does not declare")
            if declared != "read":
                controls.append(f"{tenant}: the declared secret {workload.PROBE_SECRET} was not "
                                f"read ({declared})")
        if faults:
            return broken("; ".join(faults), faults)
        if controls or missing:
            return unknown("; ".join(controls + missing), controls + missing)
        return holds("in " + ", ".join(sorted(reports)) + ": the declared secret read, "
                     "the undeclared one refused")

    @registry.rule("tenants.agent_credentials", "tenants.task", CHAPTER,
                   tolerates=("postgres_away", "restart_server", "kill_agent"),
                   about="the probe task can read neither its agent pod's service account token "
                         "nor the agent's API key: not in its environment, not in /proc, not in "
                         "the agent's memory, not in the agent's command line")
    def agent_credentials(snapshot):
        reports, missing = probe_reports(snapshot, _shared.clock(snapshot))
        faults = [fault for tenant, report in sorted(reports.items())
                  for fault in credential_faults(tenant, report)]
        if faults:
            return broken(f"{len(faults)} ways a task reaches its agent's credentials", faults)
        if missing:
            return unknown("; ".join(missing), missing)
        return holds("in " + ", ".join(sorted(reports)) + ": no token, and the agent's key "
                     "nowhere the task can read")
