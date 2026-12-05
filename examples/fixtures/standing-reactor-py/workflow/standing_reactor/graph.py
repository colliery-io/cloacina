"""The reactor of the behaviour suite's standing workload (CLOACINA-T-1393).

One reactor for each tenant, run by the graph runner on an agent of the
tenant. Its two sources:

- `standing_events`: the Kafka stream accumulator (its config is in
  `package.toml`). The self-driving workflow produces events to the tenant's
  topic and injects events through the API into this accumulator.
- `standing_polled`: a polling accumulator. Each poll gives a tick with an id
  of its own.

Each event is a JSON object with an `id`: `rx.<tenant>.<k|i|p>.<epoch>.<n>`.
The reactor is `sequential` with `when_any`: each event is one traversal. The
graph prints one line on each firing, `STANDING_REACTOR_MARK` and a JSON
object with the ids it saw. The worker's output reaches the agent's log, and
the suite's checker reads the marks there.

The names below are also in the suite's description of the workload
(`.angreal/test/bdd/suite/workload.py`); a unit test compares them.
"""
from __future__ import annotations

import json
import os
import socket
import time

import cloaca

GRAPH = "standing_reactor"
REACTOR = "standing_reactor_rx"
EVENTS = "standing_events"
POLLED = "standing_polled"
POLL_INTERVAL = "60s"
MARK = "STANDING_REACTOR_MARK "


def tenant():
    """The tenant of the agent, from the environment the bring-up gives it."""
    return os.environ.get("CLOACINA_VAR_STANDING_TENANT", "") or "unknown"


def event_ids(**sources):
    """source name -> the id of the event it holds, for each source that
    holds an event with an id."""
    found = {}
    for name, value in sources.items():
        if isinstance(value, dict) and isinstance(value.get("id"), str):
            found[name] = value["id"]
    return found


def mark_line(**sources):
    """The mark of one firing."""
    ids = event_ids(**sources)
    return MARK + json.dumps({
        "reactor": REACTOR, "ids": sorted(set(ids.values())), "sources": ids,
        "host": socket.gethostname(), "pid": os.getpid(), "at": time.time()}, sort_keys=True)


@cloaca.passthrough_accumulator
def standing_events(event):
    return event


@cloaca.polling_accumulator(interval=POLL_INTERVAL)
def standing_polled():
    return {"id": f"rx.{tenant()}.p.{int(time.time())}.0", "kind": "p"}


@cloaca.reactor(name=REACTOR, accumulators=[EVENTS, POLLED], mode="when_any")
class _Reactor:
    pass


with cloaca.ComputationGraphBuilder(
    GRAPH,
    reactor=_Reactor,
    graph={"record": {"inputs": [EVENTS, POLLED]}},
) as builder:

    @cloaca.node
    def record(standing_events, standing_polled):
        print(mark_line(standing_events=standing_events, standing_polled=standing_polled),
              flush=True)
        return {"ids": sorted(event_ids(standing_events=standing_events,
                                        standing_polled=standing_polled).values())}
