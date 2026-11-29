"""A job of the behaviour suite's standing workload (CLOACINA-T-1107) that
fails on purpose, every five minutes.

Two kinds of failure, both planned:

- `wobble` fails on attempt 1 of a scheduled run and passes on the retry. It
  reads the attempt number from the context (CLOACINA-T-1174), so the agent
  or the worker that runs the retry does not matter. A run that ends
  Completed here has used one retry.
- `settle` fails, with no retry, when the minute of the run's fire time is 0
  or 30. That run ends Failed: twice an hour, on a schedule anyone can
  compute. A run started by hand has no fire time and does not fail.

The suite's checker reads both from the run history: the attempts of
`wobble`, and the runs that failed for good against the fire times that
should.
"""
from __future__ import annotations

import json
import os
import socket
import time
from datetime import datetime

import cloaca

WORKFLOW = "standing_flaky"
RESULT_KEY = "standing_flaky_done"
PLANNED_FAILURE_MINUTES = (0, 30)


def _mark(context, task):
    """One marked line for each start of a task body."""
    line = "STANDING_MARK " + json.dumps({
        "workflow": WORKFLOW, "task": task, "scheduled_time": context.get("scheduled_time", None),
        "attempt": context.attempt,
        "host": socket.gethostname(), "pid": os.getpid(), "at": time.time()}, sort_keys=True)
    print(line, flush=True)


def planned_failure(scheduled_time):
    """True when a run with this fire time fails for good."""
    if not scheduled_time or not isinstance(scheduled_time, str):
        return False
    try:
        # Before Python 3.11, `fromisoformat` does not read a trailing Z.
        fired = datetime.fromisoformat(scheduled_time.replace("Z", "+00:00"))  # noqa: FURB162
    except ValueError:
        return False
    return fired.minute in PLANNED_FAILURE_MINUTES


def planned_wobble(scheduled_time, attempt):
    """True when `wobble` fails: attempt 1 of a run with a fire time."""
    return bool(scheduled_time) and attempt == 1


@cloaca.task(dependencies=[], retry_attempts=4)
def wobble(context):
    _mark(context, "wobble")
    if planned_wobble(context.get("scheduled_time", None), context.attempt):
        raise RuntimeError("standing_flaky: planned failure of the first attempt")
    context.set("standing_flaky_wobbled", True)
    return context


@cloaca.task(dependencies=["wobble"], retry_attempts=0)
def settle(context):
    _mark(context, "settle")
    scheduled_time = context.get("scheduled_time", None)
    if planned_failure(scheduled_time):
        raise RuntimeError("standing_flaky: planned failure of the run")
    context.set(RESULT_KEY, {"scheduled_time": scheduled_time})
    return context


# Every fifth minute.
@cloaca.trigger(on="standing_flaky", cron="*/5 * * * *")
def standing_flaky_schedule():
    pass
