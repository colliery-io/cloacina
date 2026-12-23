"""What the rules of the provider tasks share (CLOACINA-T-1394, -1395,
-1396): the query of the task rows, a run with its tasks, the disturbances
that excuse a run, and the two rules of a stopped service. Not a chapter.

Three workflows of each tenant hold provider tasks (`standing_providers`,
`standing_mysql`, `standing_aws`), each with a chapter of its own. Each
chapter reads its runs with `tasks_sql` and a subclass of `Run`.

A stopped service. The disturbance `provider_away` stops one service of the
provider tasks for some minutes (`workload.PROVIDER_SERVICES`): its record
names the service. While the service is away, a task that needs it fails its
attempt, and the retry policy of the task starts it again. A run that the
stop outlasts ends Failed: the stop explains it. A task that does not need
the service is judged as on each other day. `away_verdict` and
`back_verdict` judge each stop: what the tasks that need the service did,
and that the first run after the service was back completed.
"""

from __future__ import annotations

from .. import workload
from ..engine import broken, format_time, holds, parse_time, unknown
from . import _shared
from .run_once import short_task

TERMINAL = ("Completed", "Failed")
# A run is judged this long after it ended, so each of its calls is in the
# receiver's list of the same pass.
SETTLE_SECONDS = 60
# The disturbance that stops one service of the provider tasks.
SERVICE_AWAY = "provider_away"
# The disturbances that can give a task one more attempt, or lose a start. A
# stopped service counts for the tasks that need it only (`Run.disturbed`).
DISTURBANCES = ("kill_agent", "restart_server", "postgres_away", SERVICE_AWAY)
# A Service sends connections to a new pod some seconds after the pod is
# ready: a run that starts in this time is judged as a run of the stop.
BACK_SECONDS = 15
# The window of the query of the task rows: the runs that started in it.
WINDOW_SECONDS = 170 * 60
# A stop is judged while the query of the task rows still holds its runs.
LOOKBACK_SECONDS = 150 * 60


def tasks_sql(workflow, run_key, result_key):
    """Each task of the workflow's runs of the last WINDOW_SECONDS, with what
    names the run and what its provider tasks gave back: from the run's
    context, and from the context each task wrote (`task_*`).

    The run's context is the context of the task that ended last. In a run
    that failed, that can be a task that ran after the failed task (a task
    with no trigger rule runs after a dependency that failed), with none of
    the run's keys: the context of each task still has them."""
    return (
        "SELECT te.id AS task_id, we.id AS run_id, we.status AS run_status, "
        "we.started_at AS run_started_at, we.completed_at AS run_completed_at, "
        "te.task_name, te.status, te.attempt, te.max_attempts, te.fleet_agent_id, "
        "te.started_at, te.completed_at, "
        "left(coalesce(te.last_error, te.error_details, ''), 300) AS error, "
        "c.value::jsonb ->> 'scheduled_time' AS scheduled_time, "
        f"c.value::jsonb ->> '{run_key}' AS provider_run, "
        f"c.value::jsonb -> '{result_key}' AS result, "
        "tc.value::jsonb ->> 'scheduled_time' AS task_scheduled_time, "
        f"tc.value::jsonb ->> '{run_key}' AS task_run, "
        f"tc.value::jsonb -> '{result_key}' AS task_result "
        "FROM {schema}.task_executions te "
        "JOIN {schema}.workflow_executions we ON we.id = te.workflow_execution_id "
        "LEFT JOIN {schema}.contexts c ON c.id = we.context_id "
        "LEFT JOIN {schema}.task_execution_metadata tm ON tm.task_execution_id = te.id "
        "LEFT JOIN {schema}.contexts tc ON tc.id = tm.context_id "
        f"WHERE we.workflow_name = '{workflow}' "
        f"AND we.started_at > now() - interval '{WINDOW_SECONDS} seconds' "
        "ORDER BY te.created_at"
    )


def service_of(window):
    """The service that a `provider_away` window stopped."""
    return window.extra.get("service")


def needs(workflow, task, service):
    """True when `task` of `workflow` needs `service`. With no task: when a
    task of the workflow needs it."""
    owner, tasks = workload.PROVIDER_SERVICES.get(service, (None, ()))
    return owner == workflow and (task is None or task in tasks)


def stopped_at(snapshot, workflow, task, at):
    """True when a service that `task` of `workflow` needs was away at
    `at`. `task` is the name the server gives it."""
    return at is not None and any(
        needs(workflow, short_task(task), service_of(window)) and away(window, at, at)
        for window in snapshot.windows(SERVICE_AWAY))


def away(window, begin, finish):
    """True when [begin, finish] meets the time the service was away."""
    back = None if window.end is None else window.end + BACK_SECONDS
    return window.start <= finish and (back is None or back >= begin)


class Run:
    """One run of a workflow of provider tasks, with its tasks by their own
    names. A chapter gives the workflow, its provider tasks and the id of a
    scheduled run."""

    WORKFLOW = None
    # (task, provider) for each provider task, in the order they run.
    TASKS = ()
    # The provider tasks whose attempts another rule of the chapter counts.
    COUNTED_ELSEWHERE = ()
    # The id of a scheduled run, from its tenant and its fire time.
    run_id = None

    def __init__(self, tenant, rows):
        first = rows[0]
        self.tenant = tenant
        self.id = first.get("run_id")
        self.status = first.get("run_status")
        self.started = parse_time(first.get("run_started_at"))
        self.ended = parse_time(first.get("run_completed_at"))
        # The rows of the tasks that wrote a context, the one that ended
        # last first: where the run's context lacks a key.
        written = sorted((row for row in rows if row.get("completed_at")),
                         key=lambda row: str(row.get("completed_at")), reverse=True)

        def of_tasks(key):
            return next((row.get(key) for row in written if row.get(key)), None)

        self.fired = parse_time(first.get("scheduled_time") or of_tasks("task_scheduled_time"))
        self.tasks = {short_task(row.get("task_name")): row for row in rows}
        result = first.get("result")
        if not (isinstance(result, dict) and result.get("run")):
            result = next((row["task_result"] for row in written
                           if isinstance(row.get("task_result"), dict)
                           and row["task_result"].get("run")), result)
        self.result = result if isinstance(result, dict) else {}
        named = first.get("provider_run") or self.result.get("run") or of_tasks("task_run")
        if not named and self.fired is not None:
            named = type(self).run_id(tenant, self.fired)
        self.run = named

    def name(self):
        fired = format_time(self.fired) if self.fired is not None else "by hand"
        return f"{self.tenant} run {str(self.id)[:8]} ({self.run}, fire time {fired})"

    def attempts(self, task):
        row = self.tasks.get(task)
        return max(1, int(row.get("attempt") or 1)) if row else 0

    def max_attempts(self, task):
        """The attempts the retry policy of the task gives it."""
        value = (self.tasks.get(task) or {}).get("max_attempts")
        return int(value) if value is not None else workload.PROVIDER_TASK_ATTEMPTS

    def task_status(self, task):
        return (self.tasks.get(task) or {}).get("status")

    def agent(self, task):
        return (self.tasks.get(task) or {}).get("fleet_agent_id")

    def ran(self, task):
        """True when the task ran to an end: a task after a failed task has
        a row, and never started."""
        return self.task_status(task) in TERMINAL

    def wanted(self, task=None):
        """The status the run, or one of its tasks, must end with."""
        return "Completed"

    def span(self):
        if self.started is None:
            return None
        return self.started, self.ended if self.ended is not None else self.started

    def disturbed(self, snapshot, task=None, service_away=True):
        """True when a disturbance window overlaps the run. A stopped service
        counts only when a task of this workflow needs it: `task`, or any
        task when none is given. Not at all with `service_away` false."""
        span = self.span()
        if span is None:
            return False
        for kind in DISTURBANCES:
            if kind == SERVICE_AWAY and not service_away:
                continue
            for window in snapshot.windows(kind):
                if not window.overlaps(*span):
                    continue
                if kind != SERVICE_AWAY or needs(self.WORKFLOW, task, service_of(window)):
                    return True
        return False

    def met(self, window):
        """True when the run was active while the service of the window, one
        that a task of this workflow needs, was away."""
        span = self.span()
        return (span is not None and needs(self.WORKFLOW, None, service_of(window))
                and away(window, *span))

    def stopped(self, snapshot):
        """task -> the service it needs, for each provider task whose service
        was away while the run was active."""
        found = {}
        for window in snapshot.windows(SERVICE_AWAY):
            if self.met(window):
                service = service_of(window)
                for task in workload.PROVIDER_SERVICES[service][1]:
                    found[task] = service
        return found


def runs(snapshot, tenant, source, make, ended=True):
    """The runs of a tenant that name themselves, oldest first. With
    `ended`: only the ended, settled ones."""
    now = _shared.clock(snapshot)
    by_run = {}
    for row in snapshot.db(tenant, source):
        by_run.setdefault(row.get("run_id"), []).append(row)
    found = []
    for rows in by_run.values():
        run = make(tenant, rows)
        if run.run is None:
            continue
        if ended and not settled(run, now):
            continue
        found.append(run)
    found.sort(key=lambda run: run.started or 0)
    return found


def settled(run, now):
    return (run.status in TERMINAL and run.ended is not None
            and now - run.ended >= SETTLE_SECONDS)


def failed_tasks(run):
    return "; ".join(f"{name}: {row.get('error')}" for name, row in sorted(run.tasks.items())
                     if row.get("status") == "Failed")


def after_stopped(run, stopped, failed):
    """The failed tasks that started after a task in `stopped` ended Failed."""
    ends = [parse_time(run.tasks[task].get("completed_at")) for task in failed
            if task in stopped and run.tasks.get(task)]
    ends = [end for end in ends if end is not None]
    if not ends:
        return set()
    first = min(ends)
    return {task for task in failed if task not in stopped
            and (parse_time(run.tasks[task].get("started_at")) or 0) >= first}


def task_faults(snapshot, run):
    """What is wrong with the tasks of an ended run, from the server's rows
    alone. A task that failed while its service was stopped is not a fault
    here, and its run ended Failed for that reason: `away_verdict` judges
    its attempts."""
    faults = []
    stopped = set(run.stopped(snapshot))
    failed = [task for task, row in run.tasks.items() if row.get("status") == "Failed"]
    # A task after a stopped-service failure still runs (the default trigger
    # rule) and fails on the context the failed task did not pass on; it is a
    # consequence of the stop (CLOACINA-T-1116, standing run 14, 11:35).
    stopped |= after_stopped(run, stopped, failed)
    explained = (run.status == "Failed" and bool(failed)
                 and all(task in stopped for task in failed))
    if run.status != run.wanted() and not explained:
        errors = failed_tasks(run)
        faults.append(f"{run.name()}: ended {run.status}, not {run.wanted()}"
                      + (f" ({errors})" if errors else ""))
    for task, provider in run.TASKS:
        row = run.tasks.get(task)
        if row is None:
            faults.append(f"{run.name()}: no task {task} ({provider})")
            continue
        status = row.get("status")
        if status == "Failed" and task in stopped:
            continue
        # A task that did not start (the task before it failed) has no line
        # of its own: the line of the run and of the failed task say it.
        if status != run.wanted(task) and status in TERMINAL:
            faults.append(f"{run.name()}: {task} ({provider}) ended {status}, "
                          f"not {run.wanted(task)}: {row.get('error')}")
        if status != "Completed":
            continue
        if task in run.COUNTED_ELSEWHERE or run.disturbed(snapshot, task):
            continue
        if run.attempts(task) != 1:
            faults.append(f"{run.name()}: {task} ({provider}) took {run.attempts(task)} attempts "
                          f"with no disturbance: {row.get('error')}")
    return faults


def count_agrees(snapshot, run, task, count):
    """True when `count` things that `task` wrote agree with its attempts.
    With no disturbance: one for each attempt. Next to a stopped service of
    the workflow: not more than its attempts, because an attempt that found
    the service away wrote nothing. Next to another disturbance: not judged."""
    if run.disturbed(snapshot, service_away=False):
        return True
    if run.disturbed(snapshot):
        return count <= run.attempts(task)
    return count == run.attempts(task)


# --- a stopped service ------------------------------------------------------


def stops(snapshot, workflow):
    """The closed `provider_away` windows of the services that the workflow
    needs, while the query still holds their runs."""
    now = _shared.clock(snapshot)
    return [window for window in snapshot.windows(SERVICE_AWAY)
            if needs(workflow, None, service_of(window)) and window.end is not None
            and now - window.end <= LOOKBACK_SECONDS]


def _names(windows):
    return ", ".join(sorted({str(service_of(window)) for window in windows}))


def away_verdict(snapshot, source, make):
    """The verdict on what the runs of a workflow did while a service they
    need was stopped."""
    windows = stops(snapshot, make.WORKFLOW)
    if not windows:
        return unknown(f"no stop of a service of {make.WORKFLOW} has ended in the last "
                       f"{LOOKBACK_SECONDS // 60} minutes")
    faults = []
    met = failed = passed = others = 0
    for tenant in _shared.workload_tenants(snapshot):
        found = runs(snapshot, tenant, source, make)
        for window in windows:
            service = service_of(window)
            mine = workload.PROVIDER_SERVICES[service][1]
            for run in found:
                if not run.met(window):
                    continue
                met += 1
                what = f"{run.name()}, while {service} was stopped"
                gone = [task for task in mine if run.task_status(task) == "Failed"]
                for task in gone:
                    limit = run.max_attempts(task)
                    if run.attempts(task) != limit or limit < 2:
                        faults.append(f"{what}: {task} failed after {run.attempts(task)} "
                                      f"attempt(s); its retry policy gives {limit}: "
                                      f"{run.tasks[task].get('error')}")
                if gone and run.status != "Failed":
                    faults.append(f"{what}: {', '.join(gone)} failed and the run is {run.status}")
                failed += 1 if gone else 0
                passed += 1 if run.status == "Completed" else 0
                # No task of another provider is affected.
                for task, provider in run.TASKS:
                    if task in mine or run.task_status(task) != "Completed":
                        continue
                    if task in run.COUNTED_ELSEWHERE or run.disturbed(snapshot, task):
                        continue
                    others += 1
                    if run.attempts(task) != 1:
                        faults.append(f"{what}: {task} ({provider}) does not need the service "
                                      f"and took {run.attempts(task)} attempts")
    summary = (f"{len(windows)} stop(s) of {_names(windows)}: {met} runs were active in them; "
               f"{failed} failed at the stopped service after the attempts of the retry policy, "
               f"{passed} completed"
               + (f"; {others} tasks of other providers ran once each" if others else ""))
    if faults:
        return broken(f"{len(faults)} faults in {summary}", faults)
    if not met:
        return unknown(f"{len(windows)} stop(s) of {_names(windows)}: no ended run of "
                       f"{make.WORKFLOW} was active in them")
    return holds(summary)


def back_verdict(snapshot, source, make, read_faults):
    """The verdict on the first run of each tenant that started after a
    stopped service was back: it ended as each other run must (completed,
    but for a run that fails on purpose). `read_faults(run, others)` gives
    what is wrong with what a completed run read back; `others` are the
    ended runs of the tenant."""
    windows = stops(snapshot, make.WORKFLOW)
    if not windows:
        return unknown(f"no stop of a service of {make.WORKFLOW} has ended in the last "
                       f"{LOOKBACK_SECONDS // 60} minutes")
    now = _shared.clock(snapshot)
    faults = []
    judged = waiting = spared = 0
    for tenant in _shared.workload_tenants(snapshot):
        found = runs(snapshot, tenant, source, make, ended=False)
        ended = [run for run in found if settled(run, now)]
        for window in windows:
            after = [run for run in found
                     if run.started is not None and run.started > window.end + BACK_SECONDS]
            if not after or not settled(after[0], now):
                waiting += 1
                continue
            first = after[0]
            if first.disturbed(snapshot, service_away=False):
                spared += 1
                continue
            judged += 1
            what = (f"{first.name()}, the first run after {service_of(window)} was back at "
                    f"{format_time(window.end)}")
            if first.status != first.wanted():
                errors = failed_tasks(first)
                faults.append(f"{what}: ended {first.status}" + (f" ({errors})" if errors else ""))
                continue
            faults.extend(f"after {service_of(window)} was back at {format_time(window.end)}: "
                          f"{fault}" for fault in read_faults(first, ended))
    note = (f"; {waiting} not ended yet" if waiting else "") + (
        f"; {spared} next to another disturbance not counted" if spared else "")
    if faults:
        return broken(f"{len(faults)} faults in the first runs after {len(windows)} stop(s) of "
                      f"{_names(windows)}{note}", faults)
    if not judged:
        return unknown(f"{len(windows)} stop(s) of {_names(windows)}: no first run after them "
                       f"has ended yet{note}")
    return holds(f"{judged} first runs after {len(windows)} stop(s) of {_names(windows)}: each "
                 f"ended as it must and read back what it wrote{note}")
