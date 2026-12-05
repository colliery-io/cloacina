"""Graph runner soak with disruption (COLLIERY-I-0689, CLOACINA-A-0024).

A server (no single trust, so its reactors run on agents), a compiler and N
agents as host processes. Two reactors run on the agents:

- `market_maker_reactor` of `demo-routing-rust`, published with
  `input_strategy = "sequential"`: one firing for each event, so the firings
  can be counted against the events;
- `demo_py_graph_rx` of `demo-py-graph` (Python, `latest`).

For the whole run events are injected through the server at a steady rate,
while a disruption happens every few seconds, in turn:

- **agent**: an agent is killed (SIGKILL) and a new one is started. Its
  reactors move to a live agent at a new epoch.
- **worker**: the worker process of a reactor is killed. Its agent starts it
  again from the last checkpoint.
- **server**: the server is killed and started again. The agents connect
  again; the reactors keep their owners.

What must hold at the end, after the injection stops and the stack drains:

- every injected event is acked (no open event row);
- the sequential reactor has at least one firing row for each event injected
  into it (nothing lost; a replay after a disruption may fire one twice);
- each reactor has one live owner, and its epoch rose only with the agents
  that were killed;
- the API shows both reactors as running;
- no process panicked.

The soak prints, per disruption, how long the reactors took to come back.

Tunable via env (defaults in parens):
  CLOACINA_SOAK_RUNNER_DURATION_S      injection seconds (180)
  CLOACINA_SOAK_RUNNER_AGENTS          agent count (3)
  CLOACINA_SOAK_RUNNER_RATE            events a second, over both reactors (10)
  CLOACINA_SOAK_RUNNER_DISRUPT_S       seconds between disruptions (25)
  CLOACINA_SOAK_RUNNER_DISRUPTIONS     which, in turn (agent,worker,server)
  CLOACINA_SOAK_RUNNER_DRAIN_S         the most seconds to drain at the end (240)

Run with: `angreal test soak graph-runner`.
"""

import os
import signal
import subprocess
import time
import urllib.error

import angreal  # type: ignore

from .._utils import print_final_success, print_section_header
from ..e2e._fleet_stack import DB_URL, FleetStack
from ..e2e.compiler import FIXTURES, _poll_build_status, _stage_fixture, _upload

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
soak = angreal.command_group(name="soak", about="sustained-load soak tests")

DURATION_S = int(os.environ.get("CLOACINA_SOAK_RUNNER_DURATION_S", "180"))
AGENTS = int(os.environ.get("CLOACINA_SOAK_RUNNER_AGENTS", "3"))
RATE = float(os.environ.get("CLOACINA_SOAK_RUNNER_RATE", "10"))
DISRUPT_S = float(os.environ.get("CLOACINA_SOAK_RUNNER_DISRUPT_S", "25"))
DISRUPTIONS = [
    d.strip()
    for d in os.environ.get("CLOACINA_SOAK_RUNNER_DISRUPTIONS", "agent,worker,server").split(",")
    if d.strip()
]
DRAIN_S = float(os.environ.get("CLOACINA_SOAK_RUNNER_DRAIN_S", "240"))

SEQ_REACTOR = "market_maker_reactor"
PY_REACTOR = "demo_py_graph_rx"
REACTORS = (SEQ_REACTOR, PY_REACTOR)


def _sql(query: str) -> list[list[str]]:
    out = subprocess.run(
        ["psql", DB_URL, "-At", "-F", "\t", "-c", query],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return [line.split("\t") for line in out.splitlines() if line]


def _owners() -> dict[str, tuple[str | None, int]]:
    """Each reactor's owner agent and epoch."""
    rows = _sql(
        "select reactor_name, coalesce(agent_id, ''), epoch from cloacina_global.reactor_assignments"
    )
    return {name: (agent or None, int(epoch)) for name, agent, epoch in rows}


def _open_events() -> int:
    return int(
        _sql(
            "select count(*) from cloacina_global.delivery_outbox "
            "where kind like 'agent_reactor_event:%' and delivery_state <> 'acked'"
        )[0][0]
    )


def _firings(reactor: str) -> int:
    return int(_sql(f"select count(*) from reactor_firings where reactor_name = '{reactor}'")[0][0])


def _publish_sequential(stack: FleetStack) -> None:
    """Publish `demo-routing-rust` with `input_strategy = "sequential"`."""
    staged = _stage_fixture(stack.home, "demo-routing-rust")
    manifest = staged / "package.toml"
    text = manifest.read_text()
    assert "input_strategy" not in text, "the fixture names an input strategy already"
    manifest.write_text(text.replace("[metadata]\n", '[metadata]\ninput_strategy = "sequential"\n', 1))
    package_id = _upload(stack.home, staged)
    body = _poll_build_status(stack.home, package_id, {"success", "failed"}, timeout_s=1800.0)
    assert body.get("build_status") == "success", body


def _reactors(stack: FleetStack) -> dict[str, dict]:
    try:
        items = stack.api("GET", "/v1/health/reactors")["items"]
    except (urllib.error.URLError, ConnectionError, OSError):
        return {}
    return {r["name"]: r for r in items}


def _running(stack: FleetStack, reported_since: float | None = None) -> bool:
    """Both reactors have an owner that reports them. With `reported_since`
    (a Unix time): the owner of each has reported after that moment, so a
    report of an owner that was killed does not count."""
    listed = _reactors(stack)
    idle = ({"state": "unassigned"}, {"state": "starting"})
    if not all(name in listed and listed[name]["health"] not in idle for name in REACTORS):
        return False
    if reported_since is None:
        return True
    fresh = _sql(
        "select count(*) from cloacina_global.reactor_assignments "
        f"where agent_id is not null and status_at > to_timestamp({reported_since:.3f}) at time zone 'utc'"
    )
    return int(fresh[0][0]) >= len(REACTORS)


def _children(pid: int) -> list[int]:
    out = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout
    return [int(line) for line in out.split() if line.strip().isdigit()]


class _Injector:
    """Injects events at a steady rate and counts what the server took."""

    def __init__(self, stack: FleetStack):
        self.stack = stack
        self.sent = {SEQ_REACTOR: 0, PY_REACTOR: 0}
        self.refused = 0
        self.n = 0
        self.last = {}

    def one(self) -> None:
        self.n += 1
        n = self.n
        if n % 3 == 0:
            reactor, accumulator, event = PY_REACTOR, "py_alpha", {"bid": 100.0 + n, "ask": 100.5 + n}
        elif n % 3 == 1:
            reactor, accumulator, event = SEQ_REACTOR, "orderbook", {"best_bid": 100.0 + n, "best_ask": 100.1 + n}
        else:
            reactor, accumulator, event = SEQ_REACTOR, "pricing", {"mid_price": 100.0 + n}
        try:
            self.stack.api("POST", f"/v1/health/accumulators/{accumulator}/inject", {"event": event})
        except (urllib.error.URLError, ConnectionError, OSError):
            # The server is down for a moment (its own disruption): the event
            # was not taken, so it is not counted.
            self.refused += 1
            return
        self.sent[reactor] += 1
        self.last[accumulator] = event


@test()
@soak()
@angreal.command(
    name="graph-runner",
    about="graph runner soak — reactors on agents under steady events and disruption (agent, worker, server)",
    when_to_use=[
        "checking that no injected event is lost while agents, workers and the server are killed",
        "hunting slow problems of the graph runner: stuck events, reactors with no owner, epochs that run away",
    ],
    when_not_to_use=["unit testing", "quick validation", "environments without Docker"],
)
def graph_runner():
    print_section_header("Graph runner soak with disruption")
    print(
        f"  config: duration={DURATION_S}s agents={AGENTS} rate={RATE}/s "
        f"disruption every {DISRUPT_S}s in turn: {', '.join(DISRUPTIONS) or 'none'}"
    )
    assert (FIXTURES / "demo-py-graph").exists()
    with FleetStack("graph-runner-soak", 18096, 19016) as stack:
        print("  publishing demo-routing-rust (sequential) and demo-py-graph")
        _publish_sequential(stack)
        stack.compile_fixture("demo-py-graph", timeout_s=900.0)
        for _ in range(AGENTS):
            stack.start_agent(max_concurrency=4)

        deadline = time.time() + 180
        while not _running(stack):
            assert time.time() < deadline, f"the reactors did not start: {_reactors(stack)}"
            time.sleep(1.0)
        start_owners = _owners()
        print(f"  ok: both reactors run: {start_owners}")

        injector = _Injector(stack)
        agents_killed = 0
        workers_killed = 0
        disruptions: list[tuple[str, float]] = []
        end = time.time() + DURATION_S
        next_disruption = time.time() + DISRUPT_S
        turn = 0
        gap = 1.0 / RATE if RATE > 0 else 1.0
        while time.time() < end:
            tick = time.time()
            injector.one()
            if DISRUPTIONS and tick >= next_disruption:
                kind = DISRUPTIONS[turn % len(DISRUPTIONS)]
                turn += 1
                began = time.time()
                if kind == "agent":
                    owner = _owners().get(SEQ_REACTOR, (None, 0))[0]
                    victim = _agent_proc(stack, owner)
                    if victim is not None:
                        victim.kill()
                        victim.wait(timeout=10)
                        agents_killed += 1
                        stack.start_agent(max_concurrency=4)
                elif kind == "worker":
                    # Every worker of the agent that owns the sequential
                    # reactor: its reactors' workers.
                    owner = _owners().get(SEQ_REACTOR, (None, 0))[0]
                    proc = _agent_proc(stack, owner)
                    workers = _children(proc.pid) if proc is not None else []
                    assert workers, f"the owner agent {owner} has no worker process to kill"
                    for child in workers:
                        try:
                            os.kill(child, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    workers_killed += len(workers)
                elif kind == "server":
                    stack.restart_server()
                else:
                    raise AssertionError(f"unknown disruption '{kind}'")
                # Events keep coming while the reactors come back: each has an
                # owner that has reported since the disruption.
                acted = time.time()
                while not _running(stack, reported_since=acted):
                    assert time.time() - began < 300, f"{kind}: the reactors did not come back: {_reactors(stack)}"
                    injector.one()
                    time.sleep(gap)
                took = time.time() - began
                disruptions.append((kind, took))
                print(f"  disruption {len(disruptions)} ({kind}): the reactors ran again after {took:.0f} s")
                next_disruption = time.time() + DISRUPT_S
            time.sleep(max(0.0, gap - (time.time() - tick)))

        print_section_header("Drain")
        print(f"  injected: {injector.sent}; not taken while the server was down: {injector.refused}")
        deadline = time.time() + DRAIN_S
        while _open_events() > 0:
            assert time.time() < deadline, f"{_open_events()} event(s) still open after {DRAIN_S:.0f} s"
            time.sleep(2.0)
        print("  ok: every injected event is acked")

        # One firing row at least for each event of the sequential reactor.
        deadline = time.time() + 60
        while _firings(SEQ_REACTOR) < injector.sent[SEQ_REACTOR] and time.time() < deadline:
            time.sleep(2.0)
        fired = _firings(SEQ_REACTOR)
        assert fired >= injector.sent[SEQ_REACTOR], (
            f"{SEQ_REACTOR}: {fired} firing(s) for {injector.sent[SEQ_REACTOR]} event(s): events were lost"
        )
        print(
            f"  ok: {SEQ_REACTOR}: {fired} firing(s) for {injector.sent[SEQ_REACTOR]} event(s) "
            f"({fired - injector.sent[SEQ_REACTOR]} fired again after a disruption)"
        )
        assert injector.sent[PY_REACTOR] == 0 or _firings(PY_REACTOR) >= 1

        # One live owner each; the epochs rose only with the killed agents.
        assert _running(stack), _reactors(stack)
        owners = _owners()
        for name in REACTORS:
            agent, epoch = owners[name]
            assert agent, f"{name} has no owner: {owners}"
            rise = epoch - start_owners[name][1]
            assert rise <= agents_killed, (
                f"{name}: its epoch rose by {rise} with {agents_killed} agent(s) killed: {owners}"
            )
        print(f"  ok: owners {owners}; {agents_killed} agent(s) and {workers_killed} worker(s) killed")

        # The API lists the sequential reactor with its fires.
        listed = _reactors(stack).get(SEQ_REACTOR)
        assert listed and listed["fires"] >= 1, listed
        print(f"  ok: the API lists {SEQ_REACTOR} with {listed['fires']} fire(s) since its last start")

        # No process panicked.
        for name in sorted(p.name for p in stack.home.glob("*.log")):
            text = stack.log_text(name)
            assert "panicked at" not in text, f"a panic in {name}"
        print("  ok: no panic in any log")

        worst = max((took for _, took in disruptions), default=0.0)
        print(f"  disruptions: {len(disruptions)}; the longest took {worst:.0f} s to come back")

    print_final_success("graph runner soak passed")


def _agent_proc(stack: FleetStack, agent_id: str | None):
    """The process of the agent `agent_id`, by its log; else the first live
    agent."""
    live = [(i, p) for i, p in enumerate(stack.agent_procs) if p.poll() is None]
    if agent_id:
        for i, proc in live:
            if agent_id in stack.log_text(f"agent-{i + 1}.log"):
                return proc
    return live[0][1] if live else None
