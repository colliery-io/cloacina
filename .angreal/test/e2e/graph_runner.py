"""Fleet e2e test of the graph runner (COLLIERY-I-0689, CLOACINA-A-0024).

One live stack from `_fleet_stack.py` (a server with no single trust runs its
reactors on agents), and the fixture `demo-routing-rust` (reactor `market_maker_reactor`, socket
accumulators `orderbook` and `pricing`).

1. An agent connects: the server gives it the reactor at epoch 1, and its
   worker loads the package library.
2. Events are injected through the server. Each is acked only after the
   server has stored a checkpoint that covers it; the reactor fires and its
   firings are written.
3. A second agent connects and the first is killed. The server gives the
   reactor to the second at epoch 2. An event injected while the reactor had
   no live owner is not lost: it is acked by the second agent.

4. The reactor API answers from what the owner agent reports: the reactor,
   its owner agent and epoch, its graph and its accumulators with their
   health and counters, its last fires, and a manual fire that reaches the
   agent. A pause and a resume sent on the reactor's WebSocket reach the
   agent too (CLOACINA-T-1321). The server's `/metrics` shows the fires the
   worker counted (CLOACINA-T-1367).

5. A Python package (`demo-py-graph`): its reactor and graph run in a worker
   of their own on the agent, and an injected event fires the Python graph.
   A Python polling accumulator (`tenant-code-polling-py`) polls in its
   reactor's worker, and its value fires the graph.

The owner and the epoch of the reactor are read with `psql`, and checked
against what the API shows.

Run with: `angreal test e2e graph-runner`.
"""

import base64
import json
import os
import socket
import subprocess
import time
import urllib.parse
import urllib.request

import angreal  # type: ignore

from .._utils import print_final_success, print_section_header
from ._fleet_stack import DB_URL, FleetStack

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

REACTOR = "market_maker_reactor"
EVENT_KIND = f"agent_reactor_event:{REACTOR}"
ORDERBOOK = {"best_bid": 100.0, "best_ask": 100.1}
PRICING = {"mid_price": 100.05}
PY_REACTOR = "demo_py_graph_rx"
POLL_REACTOR = "tenant_code_polling_rx"


def _sql(query: str) -> list[list[str]]:
    """Rows of a query, as text columns."""
    out = subprocess.run(
        ["psql", DB_URL, "-At", "-F", "\t", "-c", query],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return [line.split("\t") for line in out.splitlines() if line]


def _assignment(reactor: str = REACTOR) -> dict | None:
    rows = _sql(
        # CLOACINA-T-1379: the owner and the epoch are global; the checkpoint
        # is a row of the tenant's schema (the tenant of this lane is public).
        "select coalesce(a.agent_id, ''), a.epoch, coalesce(c.version, 0), "
        "coalesce(octet_length(c.state), 0) "
        "from cloacina_global.reactor_assignments a "
        "left join public.reactor_checkpoints c "
        "on c.tenant_id = a.tenant_id and c.reactor_name = a.reactor_name "
        f"where a.reactor_name = '{reactor}'"
    )
    if not rows:
        return None
    agent, epoch, version, size = rows[0]
    return {"agent": agent or None, "epoch": int(epoch), "version": int(version), "size": int(size)}


def _events() -> dict[str, int]:
    """The reactor's event rows by state."""
    rows = _sql(
        "select delivery_state, count(*) from cloacina_global.delivery_outbox "
        f"where kind = '{EVENT_KIND}' group by 1"
    )
    return {state: int(count) for state, count in rows}


def _firings() -> int:
    return int(_sql(f"select count(*) from reactor_firings where reactor_name = '{REACTOR}'")[0][0])


def _wait(what: str, ready, timeout_s: float = 120.0):
    deadline = time.time() + timeout_s
    last = None
    while time.time() < deadline:
        last = ready()
        if last:
            return last
        time.sleep(1.0)
    raise AssertionError(f"timed out after {timeout_s:.0f} s waiting for {what}; last: {last!r}")


def _reactor(stack: FleetStack, reactor: str = REACTOR) -> dict | None:
    items = stack.api("GET", "/v1/health/reactors")["items"]
    return next((r for r in items if r["name"] == reactor), None)


def _metric_fires(stack: FleetStack) -> float:
    """`cloacina_reactor_fires_total` of the reactor in the server's `/metrics`."""
    with urllib.request.urlopen(f"{stack.server_url}/metrics", timeout=10) as resp:
        text = resp.read().decode()
    return sum(
        float(line.rsplit(" ", 1)[1])
        for line in text.splitlines()
        if line.startswith("cloacina_reactor_fires_total{") and f'reactor="{REACTOR}"' in line
    )


def _reactor_command(stack: FleetStack, command: str, reactor: str = REACTOR) -> dict:
    """Send one command on the reactor's WebSocket (`/v1/ws/reactor/{name}`)
    and give the server's answer."""
    server = urllib.parse.urlparse(stack.server_url)
    sock = socket.create_connection((server.hostname, server.port), timeout=15)
    try:
        nonce = base64.b64encode(os.urandom(16)).decode("ascii")
        sock.sendall(
            (
                f"GET /v1/ws/reactor/{reactor} HTTP/1.1\r\n"
                f"Host: {server.hostname}:{server.port}\r\n"
                "Upgrade: websocket\r\nConnection: Upgrade\r\n"
                f"Sec-WebSocket-Key: {nonce}\r\nSec-WebSocket-Version: 13\r\n"
                f"Authorization: Bearer {stack.bootstrap_key}\r\n\r\n"
            ).encode("ascii")
        )
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = sock.recv(4096)
            assert chunk, f"the server closed the upgrade: {buf[:200]!r}"
            buf += chunk
        head, _, buf = buf.partition(b"\r\n\r\n")
        assert head.startswith(b"HTTP/1.1 101"), head[:200]
        # One text frame, masked as a client's frames are.
        payload = json.dumps({"command": command}).encode()
        mask = os.urandom(4)
        sock.sendall(
            bytes([0x81, 0x80 | len(payload)])
            + mask
            + bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        )

        def need(count: int) -> None:
            nonlocal buf
            while len(buf) < count:
                chunk = sock.recv(4096)
                assert chunk, "the server closed the socket before its answer"
                buf += chunk

        # The first text frame of the server is the answer.
        while True:
            need(2)
            opcode, length, at = buf[0] & 0x0F, buf[1] & 0x7F, 2
            if length == 126:
                need(4)
                length, at = int.from_bytes(buf[2:4], "big"), 4
            elif length == 127:
                need(10)
                length, at = int.from_bytes(buf[2:10], "big"), 10
            need(at + length)
            body, buf = buf[at : at + length], buf[at + length :]
            if opcode == 0x1:
                return json.loads(body)
            assert opcode != 0x8, "the server closed the socket before its answer"
    finally:
        sock.close()


def _inject(stack: FleetStack, accumulator: str, event: dict) -> int:
    body = stack.api("POST", f"/v1/health/accumulators/{accumulator}/inject", {"event": event})
    return body["delivered"]


@test()
@e2e()
@angreal.command(
    name="graph-runner",
    about="fleet e2e: a reactor runs on an agent, checkpoints to the server, and moves when its agent dies",
    when_to_use=[
        "checking that a reactor of a package runs in a worker on an agent",
        "checking that an injected event is acked after a stored checkpoint",
        "checking that a reactor moves to a live agent at a new epoch with no lost event",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
def graph_runner():
    print_section_header("graph runner: a reactor on an agent, with failover")
    with FleetStack("graph-runner", 18094, 19014) as stack:
        print("  publishing demo-routing-rust")
        stack.compile_fixture("demo-routing-rust", timeout_s=1800.0)

        # The package is loaded: the reactor has a row, and no owner.
        row = _wait("the reactor's row", _assignment)
        assert row["agent"] is None and row["epoch"] == 0, row
        # An event with no owner waits.
        assert _inject(stack, "orderbook", ORDERBOOK) == 0
        assert _events() == {"pending": 1}, _events()
        listed = _reactor(stack)
        assert listed and listed["health"] == {"state": "unassigned"}, listed
        assert listed["owner_agent_id"] is None and listed["epoch"] == 0, listed
        assert sorted(listed["accumulators"]) == ["orderbook", "pricing"], listed
        assert listed["bound_graphs"] == ["market_maker"], listed
        print("  ok: with no agent the reactor is unassigned and an event waits")

        # 1. An agent: the reactor is placed and its worker runs.
        log_a = stack.start_agent(max_concurrency=4)
        row = _wait("the reactor to be given to the agent", lambda: (_assignment() or {}).get("agent") and _assignment())
        assert row["epoch"] == 1, row
        agent_a = row["agent"]
        _wait("the worker of the first agent to run", lambda: "the reactor's worker runs" in log_a.read_text())
        print(f"  ok: the reactor is on {agent_a} at epoch 1 and its worker runs")

        # 2. Events: acked after a stored checkpoint; the reactor fires.
        assert _inject(stack, "pricing", PRICING) == 1
        _wait("the two events to be acked", lambda: _events() == {"acked": 2}, timeout_s=60.0)
        row = _assignment()
        assert row["version"] > 0 and row["size"] > 0, row
        fired = _wait("a firing row", lambda: _firings() or None, timeout_s=30.0)
        print(f"  ok: both events acked; checkpoint {row['version']} of {row['size']} bytes stored; {fired} firing(s)")

        # The API, from the owner's report.
        listed = _wait(
            "the reactor's fires in the API",
            lambda: (_reactor(stack) or {}).get("fires", 0) >= 1 and _reactor(stack),
            timeout_s=30.0,
        )
        assert listed["health"] != {"state": "unassigned"} and not listed["paused"], listed
        # CLOACINA-T-1321: the list names the owner agent and the epoch.
        assert listed["owner_agent_id"] == agent_a and listed["epoch"] == 1, listed
        assert listed["reported_at"] and listed["health"].get("state") != "stale", listed
        graph = stack.api("GET", "/v1/health/graphs/market_maker")
        assert graph["reactor"] == REACTOR and graph["fires"] >= 1, graph
        accumulators = {a["name"]: a for a in stack.api("GET", "/v1/health/accumulators")["items"]}
        assert accumulators["pricing"]["reactor"] == REACTOR, accumulators
        assert accumulators["pricing"]["events_total"] >= 1, accumulators["pricing"]
        fires = stack.api("GET", f"/v1/health/reactors/{REACTOR}/fires")["items"]
        assert fires and fires[0]["ok"], fires
        # CLOACINA-T-1367: the worker's metrics come to the server's /metrics.
        counted = _wait(
            "the reactor's fires in the server's /metrics",
            lambda: _metric_fires(stack) >= 1 and _metric_fires(stack),
            timeout_s=30.0,
        )
        print(f"  ok: the server's /metrics shows {counted:.0f} fire(s) of the reactor on the agent")
        # A manual fire goes to the agent and shows as one.
        before = listed["fires"]
        stack.api("POST", f"/v1/health/reactors/{REACTOR}/fire", {"mode": "force_fire"})
        _wait(
            "the manual fire in the API",
            lambda: any(
                f.get("manual") for f in stack.api("GET", f"/v1/health/reactors/{REACTOR}/fires")["items"]
            ),
            timeout_s=30.0,
        )
        assert _reactor(stack)["fires"] > before
        fired = _firings()
        print(f"  ok: the API shows the reactor, its graph, accumulators and fires; a manual fire ran ({fired} firings)")

        # CLOACINA-T-1321: a pause and a resume go to the owner agent, and
        # the worker's report says what the reactor did with them.
        assert _reactor_command(stack, "pause") == {"type": "paused"}
        _wait("the agent's report to say the reactor is paused", lambda: _reactor(stack)["paused"], timeout_s=30.0)
        assert _reactor_command(stack, "resume") == {"type": "resumed"}
        _wait(
            "the agent's report to say the reactor runs again",
            lambda: not _reactor(stack)["paused"],
            timeout_s=30.0,
        )
        print("  ok: a pause and a resume on the reactor's socket reached the agent")

        # 5. A Python package: its reactor in a worker of its own.
        print("  publishing demo-py-graph")
        stack.compile_fixture("demo-py-graph", timeout_s=900.0)
        _wait(
            "the Python reactor to be given to the agent",
            lambda: (_assignment(PY_REACTOR) or {}).get("agent") == agent_a,
        )
        _wait(
            "the Python reactor's worker to report",
            lambda: (_reactor(stack, PY_REACTOR) or {}).get("health") not in (
                None, {"state": "unassigned"}, {"state": "starting"}
            ),
            timeout_s=120.0,
        )
        assert _inject(stack, "py_alpha", {"bid": 100.0, "ask": 100.5}) == 1
        py = _wait(
            "the Python graph to fire",
            lambda: (_reactor(stack, PY_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, PY_REACTOR),
            timeout_s=60.0,
        )
        assert py["bound_graphs"] == ["demo_py_graph"], py
        print(f"  ok: the Python reactor runs on the agent and fired {py['fires']} time(s)")

        # A Python polling accumulator: it polls in the worker of its reactor.
        print("  publishing tenant-code-polling-py")
        stack.compile_fixture("tenant-code-polling-py", timeout_s=900.0)
        polled = _wait(
            "the polled value to fire the graph",
            lambda: (_reactor(stack, POLL_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, POLL_REACTOR),
            timeout_s=180.0,
        )
        assert "TENANT_CODE_ACCUMULATOR_MARK" in log_a.read_text(), "the poll function ran in the agent's worker"
        assert "TENANT_CODE_ACCUMULATOR_MARK" not in stack.log_text("server.log")
        print(f"  ok: the Python polling accumulator polled on the agent and fired the graph {polled['fires']} time(s)")

        # 3. Failover: a second agent, the first is killed.
        log_b = stack.start_agent(max_concurrency=4)
        stack.agent_procs[0].kill()
        stack.agent_procs[0].wait(timeout=10)
        killed_at = time.time()
        # Injected while the reactor's owner is dead.
        _inject(stack, "pricing", {"mid_price": 101.0})
        row = _wait(
            "the reactor to move to the second agent",
            lambda: (_assignment() or {}).get("epoch") == 2 and _assignment(),
            timeout_s=180.0,
        )
        assert row["agent"] and row["agent"] != agent_a, row
        _wait("the worker of the second agent to run", lambda: "the reactor's worker runs" in log_b.read_text())
        print(f"  ok: the reactor moved to {row['agent']} at epoch 2, {time.time() - killed_at:.0f} s after the kill")
        _wait("the third event to be acked", lambda: _events() == {"acked": 3}, timeout_s=60.0)
        assert _inject(stack, "orderbook", {"best_bid": 101.0, "best_ask": 101.2}) == 1
        _wait("the fourth event to be acked", lambda: _events() == {"acked": 4}, timeout_s=60.0)
        assert _firings() > fired, (_firings(), fired)
        after = _assignment()
        assert after["agent"] == row["agent"] and after["epoch"] == 2, after
        listed = _reactor(stack)
        assert listed["owner_agent_id"] == row["agent"] and listed["epoch"] == 2, listed
        moved = _wait(
            "the Python reactor to move too",
            lambda: (_assignment(PY_REACTOR) or {}).get("epoch") == 2 and _assignment(PY_REACTOR),
            timeout_s=60.0,
        )
        assert moved["agent"] == row["agent"], moved
        print(f"  ok: no event lost; {_firings()} firing(s); checkpoint of {after['size']} bytes from the second agent")

    print_final_success("graph runner e2e passed")
