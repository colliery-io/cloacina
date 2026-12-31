"""Rules of the Run once row (CLOACINA-T-1110).

"A task runs one time" needs a count the server does not keep. Each task body
of the workload prints one mark when it starts (`workload.MARK`), and the
checker reads those marks from the agent pods' output and keeps them. These
rules compare, for each task that has ended, the number of its marks with the
number of attempts the server recorded for it. More marks than attempts is a
task that ran again; no mark is a task that never ran.

A mark names its run: a scheduled run by `schedule_id` and `scheduled_time`,
a run by hand by `run_once_tag`. A task of a run that has neither (a run by
hand with no tag) is not counted.

The scenarios of `features/run_once/` show each promise once, step by step.
These rules judge them on every pass, for every tenant.
"""

from __future__ import annotations

import json

from .. import workload
from ..engine import BROKEN, ROLL, broken, format_time, holds, log_gap, parse_time, unknown
from . import _shared

CHAPTER = "run_once"

LONG_WORKFLOW = "standing_archive"
LONG_TASK = "archive"
# The long task holds for six minutes; the promise is about a task that runs
# longer than five, past the push of work and the heartbeat periods.
LONG_TASK_MIN_SECONDS = 300

# The first task of each workflow the row reads: a task that waits for an
# agent waits from its row's creation, not from the end of a task before it.
FIRST_TASKS = {
    "standing_archive": "archive",
    "standing_hold": "hold",
    "standing_rollup": "read_interval",
    "standing_extract": "extract",
}
WORKFLOWS = tuple(sorted(FIRST_TASKS))
# A first task that started this long after its row was made waited for an agent.
WAIT_SECONDS = 60
# A task is judged this long after it ended, so the marks of its last start
# have been read by a pass.
SETTLE_SECONDS = 150
# A result in the inbox this old was not taken by the replica that waits.
INBOX_STALE_SECONDS = 600
TERMINAL = ("Completed", "Failed")

# The server's count of the results a replica stored for the replica that
# dispatched their task, by tenant (CLOACINA-T-1165). One count for each
# replica: the rule sums them.
STORED_FOR_REPLICA = "cloacina_fleet_results_stored_for_replica_total"


def stored_for_replica(snapshot):
    """(the number of replicas read, tenant -> the sum of the counter over
    the replicas)."""
    by_pod = snapshot.replica_metrics(STORED_FOR_REPLICA)
    sums = {}
    for series in by_pod.values():
        for labels, value in series:
            tenant = labels.get("tenant", "")
            sums[tenant] = sums.get(tenant, 0.0) + value
    return len(by_pod), sums

_IN = ", ".join(f"'{name}'" for name in WORKFLOWS)
# The tasks of the row's workflows of the last 170 minutes (inside the keep
# of the marks), with what names their run and what the long task wrote.
TASKS_SQL = (
    "SELECT te.id AS task_id, we.id AS run_id, we.workflow_name, te.task_name, te.status, "
    "te.attempt, te.created_at, te.started_at, te.completed_at, te.waiting_since, "
    "c.value::jsonb ->> 'schedule_id' AS schedule_id, "
    "c.value::jsonb ->> 'scheduled_time' AS scheduled_time, "
    f"c.value::jsonb ->> '{workload.RUN_TAG_KEY}' AS run_once_tag, "
    "c.value::jsonb -> 'standing_archive_done' ->> 'held_seconds' AS held_seconds "
    "FROM {schema}.task_executions te "
    "JOIN {schema}.workflow_executions we ON we.id = te.workflow_execution_id "
    "LEFT JOIN {schema}.contexts c ON c.id = we.context_id "
    f"WHERE we.workflow_name IN ({_IN}) "
    "AND we.started_at > now() - interval '170 minutes' "
    "ORDER BY te.created_at"
)

# Results stored for another replica and not taken. The inbox is a global
# table, in the schema `cloacina_global` (CLOACINA-T-1080).
GLOBAL_INBOX_SQL = (
    "SELECT task_execution_id, created_at FROM cloacina_global.fleet_result_inbox "
    f"WHERE created_at < now() - interval '{INBOX_STALE_SECONDS} seconds'"
)


def parse_mark(text):
    """The JSON object of a mark line, or None. The agent may put its own
    prefix before what the task printed."""
    at = text.find(workload.MARK) if isinstance(text, str) else -1
    if at < 0:
        return None
    try:
        value = json.loads(text[at + len(workload.MARK):].strip())
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def short_task(name):
    """A task's own name. The server stores the full name of a packaged task
    (`team_a::standing-extract-py::standing_extract::load`); a mark names the
    task as its body knows it (`load`)."""
    return str(name or "").rsplit("::", 1)[-1]


def run_key(record):
    """What names a run, from a mark or a task row: the tag of a run by hand,
    or the schedule and the fire time. None when there is neither."""
    tag = record.get(workload.RUN_TAG_KEY)
    if tag:
        return f"tag {tag}"
    if record.get("schedule_id") and record.get("scheduled_time"):
        return f"schedule {record['schedule_id']} at {record['scheduled_time']}"
    return None


def marks_by_task(snapshot, tenant):
    """(run key, workflow, task) -> the kept mark lines of that task."""
    found = {}
    for row in snapshot.logs(tenant, "marks"):
        mark = parse_mark(row.get("text"))
        if mark is None:
            continue
        key = run_key(mark)
        if key is None:
            continue
        found.setdefault((key, mark.get("workflow"), mark.get("task")), []).append(row)
    return found


class Count:
    """One ended task, with its marks."""

    def __init__(self, tenant, row, marks):
        self.tenant = tenant
        self.row = row
        self.key = run_key(row)
        self.marks = marks
        self.starts = len(marks)
        self.attempts = max(1, int(row.get("attempt") or 1))
        self.pods = sorted({mark.get("pod") or "?" for mark in marks})

    @property
    def once(self):
        return self.starts == self.attempts

    def name(self):
        return (f"{self.tenant}/{self.row.get('workflow_name')} run {self.row.get('run_id')} "
                f"({self.key}), task {self.row.get('task_name')}")

    def fault(self):
        if self.starts == 0:
            return (f"{self.name()}: never ran (no mark), the server recorded "
                    f"{self.attempts} attempt(s) and {self.row.get('status')}")
        return (f"{self.name()}: its body started {self.starts} times on {', '.join(self.pods)}, "
                f"the server recorded {self.attempts} attempt(s) and {self.row.get('status')}")

    def span(self):
        begin = parse_time(self.row.get("created_at"))
        end = parse_time(self.row.get("completed_at")) or begin
        return begin, end

    def waited(self):
        """True when the task waited for an agent before its body started."""
        if self.row.get("waiting_since"):
            return True
        made = parse_time(self.row.get("created_at"))
        if made is None:
            return False
        first = min((parse_time(mark.get("at")) for mark in self.marks
                     if parse_time(mark.get("at")) is not None), default=None)
        started = first if first is not None else parse_time(self.row.get("started_at"))
        return started is None or started - made >= WAIT_SECONDS


def ended_tasks(snapshot, tenant, only=None):
    """The counts of the ended, settled tasks of a tenant that name their run."""
    now = _shared.clock(snapshot)
    marks = marks_by_task(snapshot, tenant)
    found = []
    for row in snapshot.db(tenant, "run_once_tasks"):
        if row.get("status") not in TERMINAL or run_key(row) is None:
            continue
        if only is not None and not only(row):
            continue
        ended = parse_time(row.get("completed_at"))
        if ended is None or now - ended < SETTLE_SECONDS:
            continue
        key = (run_key(row), row.get("workflow_name"), short_task(row.get("task_name")))
        found.append(Count(tenant, row, marks.get(key, [])))
    return found


# The checker reads the agents' marks once a pass. A pod killed or replaced
# within this long after a task ended can take the task's marks with it
# before a pass read them (CLOACINA-T-1116, standing run 14: 49 s).
MARK_READ_LAG_SECONDS = 120


def excused(snapshot, count):
    """A task whose agent was killed on purpose may start again on another
    agent, and the marks of a killed pod read after its death are lost. A
    task with no mark is also excused when a pod was killed or rolled within
    MARK_READ_LAG_SECONDS after it ended: its marks went with the pod. A task
    that started more than once is excused only next to a kill."""
    begin, end = count.span()
    if begin is None:
        return False
    if any(window.overlaps(begin, end) for window in snapshot.windows("kill_agent")):
        return True
    if count.starts:
        return False
    late = (end or begin) + MARK_READ_LAG_SECONDS
    return any(window.overlaps(begin, late)
               for kind in ("kill_agent", ROLL) for window in snapshot.windows(kind))


def log_gap_of(snapshot, count):
    """Why a task with fewer marks than attempts cannot be judged: its time
    overlaps a gap of the marks of its tenant, so its mark may be in a log
    that the checker could not read (CLOACINA-T-1588), or it ended before the
    first mark the checker could read (CLOACINA-T-1768). None when the marks
    of its time were read."""
    if count.starts >= count.attempts:
        return None
    begin, end = count.span()
    if begin is None:
        return None
    kept_from = snapshot.log_kept_from(count.tenant, "marks")
    if kept_from is not None and end < kept_from:
        return f"the marks kept start at {format_time(kept_from)}"
    return log_gap(snapshot.log_gaps(count.tenant, "marks"), begin, end)


def judge_counts(snapshot, counts, what):
    """A verdict for counts of one promise."""
    if not counts:
        return unknown(f"no {what} has ended in the window yet")
    kept = sum(len(snapshot.logs(tenant, "marks")) for tenant in _shared.workload_tenants(snapshot))
    if not kept:
        # Not one mark of any task in any tenant: the marks are not read, or
        # not printed. That says nothing about the tasks.
        return unknown(f"no mark of any task is kept, for {len(counts)} ended {what}s: the "
                       "agents' output is not read, or the tasks print no mark")
    faults, unjudged = [], []
    spared = 0
    for count in counts:
        if count.once:
            continue
        if excused(snapshot, count):
            spared += 1
            continue
        why = log_gap_of(snapshot, count)
        if why:
            unjudged.append(f"{count.name()}: cannot judge, {why}")
            continue
        faults.append(count.fault())
    if faults:
        return broken(f"{len(faults)} of {len(counts)} {what}s did not run one time",
                      faults + unjudged)
    judged = len(counts) - spared - len(unjudged)
    gaps = f"{len(unjudged)} in a time of unread agent log not judged" if unjudged else ""
    if unjudged and not judged:
        return unknown(f"no {what} can be judged: {gaps}", unjudged)
    notes = [note for note in (f"{spared} next to a killed agent not counted" if spared else "",
                               gaps) if note]
    note = f" ({'; '.join(notes)})" if notes else ""
    return holds(f"{judged} {what}s each ran one time{note}", unjudged)


def register(registry):
    _shared.need_clock(registry)
    registry.need_db("run_once_tasks", TASKS_SQL)
    registry.need_admin_db("run_once_global_inbox", GLOBAL_INBOX_SQL)
    registry.need_logs("marks", "agents", workload.MARK.strip())

    @registry.rule("run_once.long_task", "run_once.long_task", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each run of the long job held for more than five minutes, ended "
                         "completed, and its body started once for each attempt")
    def long_task(snapshot):
        counts = []
        short = []
        for tenant in _shared.workload_tenants(snapshot):
            for count in ended_tasks(snapshot, tenant,
                                     lambda row: row.get("workflow_name") == LONG_WORKFLOW
                                     and short_task(row.get("task_name")) == LONG_TASK):
                counts.append(count)
                held = count.row.get("held_seconds")
                if count.row.get("status") != "Completed":
                    short.append(f"{count.name()}: ended {count.row.get('status')}")
                elif held is None or float(held) < LONG_TASK_MIN_SECONDS:
                    short.append(f"{count.name()}: held {held} s, not more than "
                                 f"{LONG_TASK_MIN_SECONDS}")
        verdict = judge_counts(snapshot, counts, "long task")
        if short and verdict.state != BROKEN:
            return broken(f"{len(short)} of {len(counts)} long tasks did not complete a long hold",
                          short)
        if short:
            verdict.details.extend(short)
        return verdict

    @registry.rule("run_once.no_free_agent", "run_once.no_free_agent", CHAPTER,
                   tolerates=("postgres_away",),
                   about="each task that waited for a free agent of its tenant then ran, and its "
                         "body started once for each attempt")
    def no_free_agent(snapshot):
        counts = []
        for tenant in _shared.workload_tenants(snapshot):
            for count in ended_tasks(snapshot, tenant,
                                     lambda row: FIRST_TASKS.get(row.get("workflow_name"))
                                     == short_task(row.get("task_name"))):
                if count.waited():
                    counts.append(count)
        return judge_counts(snapshot, counts, "task that waited for an agent")

    @registry.rule("run_once.other_replica", "run_once.other_replica", CHAPTER,
                   tolerates=("postgres_away",),
                   about="with two server replicas, once the server's count of results stored "
                         "for the dispatching replica is above zero: each ended task of the row's "
                         "workflows ran once for each attempt, and no stored result was left "
                         "untaken")
    def other_replica(snapshot):
        replicas, sums = stored_for_replica(snapshot)
        if replicas < workload.SERVER_REPLICAS:
            return unknown(f"the metrics of {replicas} server replica(s) were read; the promise "
                           f"needs {workload.SERVER_REPLICAS}")
        tenants = _shared.workload_tenants(snapshot)
        stored = {tenant: int(sums.get(tenant, 0)) for tenant in tenants}
        if not any(stored.values()):
            return unknown("no result reached a replica that did not dispatch its task since "
                           "the replicas started (the server's count is 0): the case did not "
                           "happen")
        counts = []
        rows = {}
        for tenant in tenants:
            for row in snapshot.db(tenant, "run_once_tasks"):
                rows[str(row.get("task_id")).lower()] = (tenant, row)
            if stored[tenant]:
                counts.extend(ended_tasks(snapshot, tenant))
        left = []
        for item in snapshot.db(None, "run_once_global_inbox"):
            task_id = str(item.get("task_execution_id")).lower()
            tenant, row = rows.get(task_id, (None, None))
            if row is not None and row.get("status") != "Completed":
                left.append(f"{tenant}/{row.get('workflow_name')} task {row.get('task_name')} "
                            f"({task_id}): a result stored at {item.get('created_at')} was not "
                            f"taken, the task is {row.get('status')}")
        verdict = judge_counts(snapshot, counts, "task")
        verdict.evidence = ("results stored for the dispatching replica: "
                            + ", ".join(f"{t} {n}" for t, n in stored.items()) + "; "
                            + verdict.evidence)
        if left:
            return broken(f"{len(left)} stored results were not taken", left + verdict.details)
        return verdict
