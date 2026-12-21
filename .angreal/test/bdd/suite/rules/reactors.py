"""Rules of the chapter "Reactors" (CLOACINA-T-1393, COLLIERY-I-0704).

Each tenant runs one reactor on an agent (`workload.REACTOR`): a Kafka stream
accumulator on the tenant's topic of the standing Redpanda broker, and a
polling accumulator. The self-driving workflow produces events to the topic
and injects events through the API, each with an id, and keeps what it sent
in its context: the id of each event, and the partition and offset of a
produced one.

What says an event reached a firing, from two sources:

- the marks: the graph prints `STANDING_REACTOR_MARK` and the ids it saw on
  each firing. The worker's output reaches the agent's log, and the checker
  keeps those lines. The lines of a killed pod after the last read are lost;
- the stored firings: the server writes a row of `<tenant>.reactor_firings`
  for each firing of a checkpoint it stored, before it answers "stored". The
  payload holds the values of the firing, where the ids are plain text.

An event counts as fired when a mark or a stored firing names it.

The Kafka provider commits an offset only after the server stored the
checkpoint that covers the message (`after_stored`). So a produced event at an
offset below its partition's committed offset is in a stored firing. The
checker reads the committed offsets (`rpk group describe`) before the
database, in each pass.

After a takeover, the server refuses a checkpoint of an older epoch and logs
it (`delivery_ws.rs`, `REFUSED`). The stored checkpoint of a reactor carries
the epoch of the owner that wrote it, or that started from it.
"""

from __future__ import annotations

import json
import re

from .. import workload
from ..engine import Missing, broken, format_time, holds, log_gap, parse_time, unknown
from . import _shared

CHAPTER = "reactors"

# An event is judged once it is this old: the driver's run, the reactor's
# queue and a checkpoint are over by then.
EVENT_SETTLE_SECONDS = 600
# The stored firings the rules read; more than the three hours of the
# driver's runs.
FIRINGS_HOURS = 4
# The windows the rule of lost firings judges, and the events of each: those
# sent from this long before the window's start to its end.
WINDOW_KINDS = ("kill_agent", "restart_server", "postgres_away", "roll")
BEFORE_WINDOW_SECONDS = 300
# A window older than this is not judged: its events may be out of the read.
WINDOW_LOOKBACK_SECONDS = 2 * 3600 + 1800
# The owner of a reactor stores a checkpoint at each firing, and the polling
# accumulator fires each minute: this long after a takeover, the stored
# checkpoint is of the owner's epoch.
OWNER_GRACE_SECONDS = 600
# A refusal of the owner's own checkpoint this long after it took the reactor
# is a fault; before, the owner and the epoch may still be in the change.
OWNER_SETTLE_SECONDS = 5
# What the server logs when it refuses a checkpoint (delivery_ws.rs).
REFUSED = "a checkpoint of an agent that is not the owner at that epoch is refused"

# `escape`: the payload as text, its printable bytes as they are; the ids are
# plain text in it.
FIRINGS_SQL = (
    "SELECT id, fired_at, encode(payload, 'escape') AS payload "
    "FROM {schema}.reactor_firings "
    f"WHERE reactor_name = '{workload.REACTOR}' "
    f"AND fired_at > now() - interval '{FIRINGS_HOURS} hours' "
    "ORDER BY fired_at"
)
CHECKPOINT_SQL = (
    "SELECT tenant_id, reactor_name, epoch, version, stored_at "
    "FROM {schema}.reactor_checkpoints "
    f"WHERE reactor_name = '{workload.REACTOR}'"
)
# The owner and the epoch are global rows (CLOACINA-T-1379).
ASSIGNMENTS_SQL = (
    "SELECT tenant_id, reactor_name, agent_id, epoch, assigned_at, status_at "
    "FROM cloacina_global.reactor_assignments "
    f"WHERE reactor_name = '{workload.REACTOR}'"
)

_ANSI = re.compile(r"\x1b\[[0-9;]*m")
_FIELD = re.compile(r'([A-Za-z_][A-Za-z0-9_.]*)=("(?:[^"\\]|\\.)*"|\S+)')


# --- reading -------------------------------------------------------------------


def parse_mark(text):
    """The JSON object of a reactor's mark line, or None. The agent logs the
    worker's line as its message and may put fields after it (`pid=…`); in
    JSON format the line is in `fields.message`."""
    text = _ANSI.sub("", text or "")
    stripped = text.strip()
    if stripped.startswith("{"):
        try:
            line = json.loads(stripped)
        except ValueError:
            line = None
        if isinstance(line, dict):
            fields = line.get("fields") if isinstance(line.get("fields"), dict) else line
            message = fields.get("message")
            if isinstance(message, str):
                text = message
    at = text.find(workload.REACTOR_MARK)
    if at < 0:
        return None
    try:
        value, _end = json.JSONDecoder().raw_decode(text[at + len(workload.REACTOR_MARK):].lstrip())
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def log_fields(text):
    """The fields of a server log line: of a JSON line, or the `name=value`
    pairs of a text line."""
    text = _ANSI.sub("", text or "").strip()
    if text.startswith("{"):
        try:
            line = json.loads(text)
        except ValueError:
            line = None
        if isinstance(line, dict):
            fields = dict(line.get("fields") or {}) if isinstance(line.get("fields"), dict) else {}
            fields.update({k: v for k, v in line.items() if k != "fields"})
            return fields
    found = {}
    for name, value in _FIELD.findall(text):
        if value.startswith('"'):
            try:
                value = json.loads(value)
            except ValueError:
                value = value.strip('"')
        found[name] = value
    return found


def _int(value):
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


def sent_events(snapshot, tenant):
    """The events the self-driving workflow of a tenant sent and the broker
    or the server took: `{id, kind, at, partition, offset}`."""
    events = []
    for record in _shared.driver_actions(snapshot, tenant):
        action = record.get("action")
        if action == workload.REACTOR_PRODUCE_ACTION and _shared.accepted(record):
            for event in record.get("events") or []:
                if not isinstance(event, dict) or not event.get("id") or event.get("error_code"):
                    continue
                events.append({"id": event["id"], "kind": "produced", "at": record["at_epoch"],
                               "partition": _int(event.get("partition")),
                               "offset": _int(event.get("offset"))})
        elif action == workload.REACTOR_INJECT_ACTION:
            for event in record.get("events") or []:
                if not isinstance(event, dict) or not event.get("id") or not _shared.accepted(event):
                    continue
                events.append({"id": event["id"], "kind": "injected",
                               "at": parse_time(event.get("sent_at")) or record["at_epoch"],
                               "partition": None, "offset": None})
    return events


def stored_ids(rows):
    """id -> the number of stored firings that name it."""
    found = {}
    for row in rows:
        for ident in set(workload.EVENT_ID.findall(str(row.get("payload") or ""))):
            found[ident] = found.get(ident, 0) + 1
    return found


def marked_ids(lines):
    """id -> the number of marks that name it, and the pods that printed."""
    found, pods = {}, set()
    for line in lines:
        mark = parse_mark(line.get("text"))
        if mark is None:
            continue
        if line.get("pod"):
            pods.add(line["pod"])
        for ident in mark.get("ids") or []:
            if isinstance(ident, str):
                found[ident] = found.get(ident, 0) + 1
    return found, pods


class Fired:
    """What says which events of one tenant reached a firing."""

    def __init__(self, snapshot, tenant):
        self.stored = stored_ids(snapshot.db(tenant, "reactor_firings"))
        try:
            self.marked, self.pods = marked_ids(snapshot.logs(tenant, "reactor_marks"))
            self.gaps = snapshot.log_gaps(tenant, "reactor_marks")
            self.marks_away = None
        except Missing as exc:
            self.marked, self.pods, self.gaps, self.marks_away = {}, set(), [], str(exc)

    def seen(self, ident):
        return ident in self.marked or ident in self.stored

    def unread(self, event, now):
        """Why an event that is in no firing cannot be judged: a gap of the
        marks after it was sent (CLOACINA-T-1588). None when the marks of
        that time were read."""
        return log_gap(self.gaps, event["at"], now)

    def polled(self):
        return len({i for i in list(self.marked) + list(self.stored) if ".p." in i})


def _due(events, now):
    return [event for event in events if now - event["at"] >= EVENT_SETTLE_SECONDS]


def _event_text(tenant, event):
    where = (f", partition {event['partition']} offset {event['offset']}"
             if event["kind"] == "produced" else "")
    return f"{tenant} {event['kind']} {event['id']} at {format_time(event['at'])}{where}"


def _gaps_note(unjudged):
    return (f"; {len(unjudged)} events in a time of unread agent log not judged"
            if unjudged else "")


def _marks_note(fired_by_tenant):
    away = sorted({f.marks_away for f in fired_by_tenant.values() if f.marks_away})
    return f"; the marks are not read ({away[0]}), the stored firings are" if away else ""


# --- judging ---------------------------------------------------------------------


def judge_every_event(snapshot):
    now = _shared.clock(snapshot)
    due_count, faults, kinds, polled = 0, [], {"produced": 0, "injected": 0}, 0
    fired_by_tenant, unjudged = {}, []
    for tenant in _shared.workload_tenants(snapshot):
        fired = Fired(snapshot, tenant)
        fired_by_tenant[tenant] = fired
        polled += fired.polled()
        for event in _due(sent_events(snapshot, tenant), now):
            due_count += 1
            if not fired.seen(event["id"]):
                why = fired.unread(event, now)
                if why:
                    unjudged.append(f"{_event_text(tenant, event)}: cannot judge, {why}")
                    continue
                faults.append(f"{_event_text(tenant, event)}: in no firing")
            kinds[event["kind"]] += 1
    note = _marks_note(fired_by_tenant) + _gaps_note(unjudged)
    if not due_count:
        return unknown(f"no event sent by a self-driving workflow is {EVENT_SETTLE_SECONDS} s old "
                       f"yet{note}")
    if faults:
        return broken(f"{len(faults)} of {due_count} events reached no firing{note}",
                      faults + unjudged)
    if len(unjudged) == due_count:
        return unknown(f"no event can be judged{note}", unjudged)
    return holds(f"{due_count - len(unjudged)} events ({kinds['produced']} produced, "
                 f"{kinds['injected']} injected) each reached a firing; {polled} polled ticks "
                 f"fired{note}", unjudged)


def judged_windows(snapshot, now):
    """(closed windows to judge, windows still settling)."""
    closed, settling = [], []
    for window in snapshot.windows():
        if window.kind not in WINDOW_KINDS or now - window.start > WINDOW_LOOKBACK_SECONDS:
            continue
        if window.closes is None or now < window.closes:
            settling.append(window)
        else:
            closed.append(window)
    return closed, settling


def judge_no_lost_firing(snapshot):
    now = _shared.clock(snapshot)
    tenants = _shared.workload_tenants(snapshot)
    closed, settling = judged_windows(snapshot, now)
    pending = f"; {len(settling)} window(s) still settling" if settling else ""
    if not closed:
        return unknown(f"no kill, server restart, Postgres outage or roll has closed in the last "
                       f"{WINDOW_LOOKBACK_SECONDS // 60} min{pending}")
    sent = {tenant: sent_events(snapshot, tenant) for tenant in tenants}
    fired = {tenant: Fired(snapshot, tenant) for tenant in tenants}
    judged, faults, details, owners, unjudged = 0, [], [], 0, []
    for window in closed:
        if window.kind == "kill_agent":
            hit = [window.extra.get("tenant")] if window.extra.get("tenant") in tenants else []
            if window.extra.get("reactor"):
                owners += 1
        else:
            hit = tenants
        begin, end = window.start - BEFORE_WINDOW_SECONDS, window.end or window.start
        count = 0
        for tenant in hit:
            for event in _due(sent[tenant], now):
                if not begin <= event["at"] <= end:
                    continue
                if fired[tenant].seen(event["id"]):
                    count += 1
                    continue
                why = fired[tenant].unread(event, now)
                if why:
                    unjudged.append(f"{window.label()}: {_event_text(tenant, event)}: "
                                    f"cannot judge, {why}")
                    continue
                count += 1
                faults.append(f"{window.label()}: {_event_text(tenant, event)}: in no firing")
        judged += count
        details.append(f"{window.label()}: {count} events sent around it")
    details = unjudged + details
    note = _marks_note(fired) + _gaps_note(unjudged)
    if faults:
        return broken(f"{len(faults)} of {judged} events sent around {len(closed)} window(s) "
                      f"reached no firing{pending}{note}", faults + details)
    if not judged:
        return unknown(f"{len(closed)} window(s), and no event was sent around one{pending}{note}",
                       details)
    owned = f", {owners} of them a kill of a reactor's owner" if owners else ""
    return holds(f"{judged} events sent around {len(closed)} window(s){owned} each reached a "
                 f"firing{pending}{note}", details)


def judge_committed_offset(snapshot):
    checked, faults, details, committed_any = 0, [], [], False
    for tenant in _shared.workload_tenants(snapshot):
        group = snapshot.kafka(tenant)
        committed = {}
        for row in group.get("partitions") or []:
            if row.get("committed") is not None and row.get("topic") == workload.reactor_topic(tenant):
                committed[int(row["partition"])] = int(row["committed"])
        if committed:
            committed_any = True
        details.append(f"{tenant} {group.get('group')}: committed " + (", ".join(
            f"partition {p} at {o}" for p, o in sorted(committed.items())) or "nothing"))
        stored = stored_ids(snapshot.db(tenant, "reactor_firings"))
        for event in sent_events(snapshot, tenant):
            if event["kind"] != "produced" or event["offset"] is None:
                continue
            mark = committed.get(event["partition"])
            if mark is None or event["offset"] >= mark:
                continue
            checked += 1
            if event["id"] not in stored:
                faults.append(f"{_event_text(tenant, event)}: below the committed offset {mark}, "
                              "and in no stored firing")
    if faults:
        return broken(f"{len(faults)} of {checked} produced events below a committed offset are "
                      "in no stored checkpoint's firings", faults + details)
    if not committed_any:
        return unknown("no consumer group of a reactor has committed an offset", details)
    if not checked:
        return unknown("no produced event of the window is below a committed offset", details)
    return holds(f"{checked} produced events below a committed offset are each in a stored "
                 "firing", details)


def _assignments(snapshot):
    rows = {}
    for row in snapshot.db(None, "reactor_assignments"):
        rows[str(row.get("tenant_id") or "")] = row
    return rows


def refusals(lines):
    """The refused checkpoints of the reactor in the server's lines:
    `{at, agent, epoch}`."""
    found = []
    for line in lines:
        fields = log_fields(line.get("text"))
        if fields.get("reactor") not in (None, workload.REACTOR):
            continue
        epoch = _int(fields.get("epoch"))
        if epoch is None:
            continue
        found.append({"at": parse_time(line.get("at")), "agent": str(fields.get("agent_id") or ""),
                      "epoch": epoch})
    return found


def judge_stale_epoch(snapshot):
    now = _shared.clock(snapshot)
    tenants = _shared.workload_tenants(snapshot)
    assignments = _assignments(snapshot)
    faults, details, takeovers = [], [], 0
    owners = {}  # agent -> (tenant, epoch, assigned_at)
    pod_tenant = {}
    for window in snapshot.windows("kill_agent"):
        if window.extra.get("pod") and window.extra.get("tenant"):
            pod_tenant[window.extra["pod"]] = window.extra["tenant"]
    for tenant in tenants:
        row = assignments.get(tenant)
        try:
            pod_tenant.update({pod: tenant for pod in marked_ids(snapshot.logs(tenant, "reactor_marks"))[1]})
        except Missing:
            pass
        if row is None:
            details.append(f"{tenant}: the reactor has no assignment")
            continue
        epoch, agent = _int(row.get("epoch")) or 0, row.get("agent_id")
        assigned = parse_time(row.get("assigned_at"))
        takeovers += max(0, epoch - 1)
        if agent:
            owners[agent] = (tenant, epoch, assigned)
        stored = snapshot.db(tenant, "reactor_checkpoint")
        stored_epoch = _int(stored[0].get("epoch")) if stored else None
        details.append(f"{tenant}: owner {agent or 'none'} at epoch {epoch}, stored checkpoint of "
                       f"epoch {stored_epoch if stored_epoch is not None else 'none'}")
        if stored_epoch is None:
            continue
        if stored_epoch > epoch:
            faults.append(f"{tenant}: the stored checkpoint is of epoch {stored_epoch}, above the "
                          f"reactor's epoch {epoch}")
        elif (stored_epoch < epoch and agent and assigned is not None
              and now - assigned > OWNER_GRACE_SECONDS):
            faults.append(f"{tenant}: the stored checkpoint is of epoch {stored_epoch}; the owner "
                          f"of epoch {epoch} has held the reactor since {format_time(assigned)}")
    stale = 0
    for refusal in refusals(snapshot.logs(None, "reactor_refusals")):
        owner = owners.get(refusal["agent"])
        if owner is not None and refusal["epoch"] == owner[1]:
            if owner[2] is not None and refusal["at"] is not None \
                    and refusal["at"] > owner[2] + OWNER_SETTLE_SECONDS:
                faults.append(f"{owner[0]}: the checkpoint of the owner {refusal['agent']} at its "
                              f"epoch {refusal['epoch']} was refused at {format_time(refusal['at'])}")
            continue
        tenant = pod_tenant.get(refusal["agent"])
        row = assignments.get(tenant) if tenant else None
        if row is not None and refusal["epoch"] >= (_int(row.get("epoch")) or 0):
            continue
        stale += 1
        details.append(f"refused at {format_time(refusal['at'])}: {refusal['agent']} "
                       f"({tenant or 'tenant not known'}) at epoch {refusal['epoch']}")
    if faults:
        return broken(f"{len(faults)} faults of the epoch of a reactor's checkpoint", faults + details)
    if stale:
        return holds(f"{stale} checkpoints of a stale epoch were refused; the stored checkpoint "
                     "of each reactor is of its owner's epoch", details)
    return unknown(f"no checkpoint of a stale epoch was sent (the reactors were given to an agent "
                   f"again {takeovers} time(s) so far); the stored checkpoint of each reactor is "
                   "of its owner's epoch", details)


def register(registry):
    _shared.need_clock(registry)
    _shared.need_driver_runs(registry)
    registry.need_db("reactor_firings", FIRINGS_SQL)
    registry.need_db("reactor_checkpoint", CHECKPOINT_SQL)
    registry.need_admin_db("reactor_assignments", ASSIGNMENTS_SQL)
    registry.need_logs("reactor_marks", "agents", workload.REACTOR_MARK.strip())
    registry.need_logs("reactor_refusals", "server", REFUSED)

    # A disturbance can hold an event past the settle time; once its window
    # closes, the rule of lost firings judges the events around it.
    registry.rule("reactors.every_event", "reactors.every_event", CHAPTER,
                  tolerates=("kill_agent", "restart_server", "postgres_away"),
                  about="each event a self-driving workflow produced to its tenant's topic or "
                        "injected through the API, once 10 minutes old, is in a firing of the "
                        "tenant's reactor: in a mark of its graph or in a stored firing")(
        judge_every_event)
    # Judged after a window closes: a fault is not excused by a window.
    registry.rule("reactors.no_lost_firing", "reactors.no_lost_firing", CHAPTER,
                  about="each event sent from 5 minutes before a kill of an agent of its tenant, "
                        "a server restart, a Postgres outage or a roll to the window's end is in "
                        "a firing once the window has closed")(judge_no_lost_firing)
    # No disturbance excuses an offset past a checkpoint: that is a lost event.
    registry.rule("reactors.committed_offset", "reactors.committed_offset", CHAPTER,
                  about="each produced event at an offset below its partition's committed offset "
                        "is in a firing of a stored checkpoint")(judge_committed_offset)
    # No disturbance excuses a stale checkpoint that was stored.
    registry.rule("reactors.stale_epoch", "reactors.stale_epoch", CHAPTER,
                  about="the server refused a checkpoint of an epoch below the reactor's, and the "
                        "stored checkpoint of each reactor is of its owner's epoch; cannot judge "
                        "while no stale checkpoint was sent")(judge_stale_epoch)
