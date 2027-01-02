"""Fleet e2e test of the graph runner (COLLIERY-I-0689, CLOACINA-A-0024).

One live stack from `harness/fleet_stack.py` (a server with no single trust runs its
reactors on agents), and the fixture `demo-routing-rust` (reactor `market_maker_reactor`, socket
accumulators `maker_orderbook` and `maker_pricing`). `STEPS` lists the checks, in order.

The owner and the epoch of the reactor are read with `psql`, and checked
against what the API shows.

Run with: `angreal test e2e graph-runner`.
"""

import base64
import json
import os
import re
import socket
import subprocess
import time
import urllib.parse
import urllib.request
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

import angreal  # type: ignore
from harness.api import get_text
from harness.cloacinactl import cloacinactl
from harness.fixtures import copy_package, replace_in_files, stage_fixture
from harness.fleet_stack import FleetStack
from harness.metrics import metric_sum
from harness.output import print_final_success, print_section_header
from harness.paths import FIXTURES, REPO_ROOT
from harness.steps import run_steps
from harness.waits import wait_for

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
RUST_POLL_REACTOR = "tenant_code_polling_rs_rx"
RUST_POLL_MARK = "TENANT_CODE_RUST_ACCUMULATOR_MARK"
RESTORED = "polling accumulator restored last output from checkpoint"
# CLOACINA-T-1382: the native provider of the member and stream fixtures.
PROVIDER = "native-reactive-provider-fixture"
PROVIDER_PATH_MARK = "__NATIVE_REACTIVE_PROVIDER__"
PROVIDER_LIBRARY = ("native-reactive-provider-fixture", "native_reactive_provider_fixture")
MEMBER_REACTOR = "tenant_code_member_rx"
MEMBER_MARK = "NATIVE_REACTOR_MEMBER_MARK"
STREAM_REACTOR = "tenant_code_stream_rx"
STREAM_MARK = "NATIVE_STREAM_SOURCE_MARK"
# CLOACINA-T-1727: a workflow that subscribes to each reactor above but the
# member's, with a `when` on the payload.
# CLOACINA-T-1736: a package with a reactor and no graph, in each language. The
# Python one does not load in the environment `BROKEN_ENV`.
PY_ONLY_REACTOR = "reactor_only_py_rx"
RUST_ONLY_REACTOR = "shared_rx"
BROKEN_ENV = {"CLOACINA_VAR_REACTOR_ONLY_PY_BROKEN": "1"}
SUBSCRIBER = "firing-subscriber-py"
SUBSCRIBER_WORKFLOW = "firing_subscriber"


def _events(stack: FleetStack) -> dict[str, int]:
    """The reactor's event rows by state."""
    rows = stack.database.rows(
        "select delivery_state, count(*) from cloacina_global.delivery_outbox "
        f"where kind = '{EVENT_KIND}' group by 1"
    )
    return {state: int(count) for state, count in rows}


def _firings(stack: FleetStack) -> int:
    return int(stack.database.rows(f"select count(*) from reactor_firings where reactor_name = '{REACTOR}'")[0][0])


def _reactor(stack: FleetStack, reactor: str = REACTOR) -> dict | None:
    return stack.reactors().get(reactor)


def _reactor_state(stack: FleetStack, reactor: str) -> str | None:
    """The state in the health of the reactor. `None`: the reactor is not listed."""
    return ((_reactor(stack, reactor) or {}).get("health") or {}).get("state")


def _wait_fires_above(stack: FleetStack, before: int, what: str, timeout_s: float = 30.0) -> int:
    """Wait for the reactor's count of fires in the API to pass `before`; give the count."""
    deadline = time.time() + timeout_s
    while True:
        count = (_reactor(stack) or {}).get("fires", 0)
        if count > before:
            return count
        if time.time() >= deadline:
            raise AssertionError(
                f"{what}: the API shows {count} fire(s) of the reactor after {timeout_s:.0f} s, "
                f"and it showed {before} before"
            )
        time.sleep(1.0)


def _metric_fires(stack: FleetStack) -> float:
    """`cloacina_reactor_fires_total` of the reactor in the server's `/metrics`."""
    text = get_text(f"{stack.server_url}/metrics", timeout_s=10)
    return metric_sum(text, "cloacina_reactor_fires_total", f'reactor="{REACTOR}"')


def _lines(log, *parts: str) -> list[str]:
    """The lines of a log file that have each of `parts`."""
    return [line for line in log.read_text().splitlines() if all(part in line for part in parts)]


def _stage_provider(stack: FleetStack) -> Path:
    """A copy of the native provider fixture with the paths of this checkout
    in its Cargo.toml. The compiler builds a copy of a bundled provider, so
    the crate cannot name the cloacina crates by a relative path."""
    return copy_package(
        REPO_ROOT / "examples" / "constructor-contract" / PROVIDER,
        stack.home / f"staged-{PROVIDER}",
        ignore=("target", "Cargo.lock"),
    )


def _publish_with_provider(stack: FleetStack, fixture: str, provider: Path, timeout_s: float) -> None:
    """Publish a fixture that names the staged provider, and wait for its
    build. A Rust fixture names it as a dependency in `Cargo.toml` (the
    compiler bundles the provider of a `from = ..` reference from there); a
    Python fixture names it in `[metadata.providers]` of `package.toml`."""
    if (FIXTURES / fixture / "Cargo.toml").exists():
        dst = stage_fixture(stack.home, fixture)
        named_in = dst / "Cargo.toml"
    else:
        dst = copy_package(FIXTURES / fixture, stack.home / f"staged-{fixture}")
        named_in = dst / "package.toml"
    text = named_in.read_text()
    assert PROVIDER_PATH_MARK in text, f"{fixture}/{named_in.name} has no {PROVIDER_PATH_MARK}"
    named_in.write_text(text.replace(PROVIDER_PATH_MARK, str(provider)))
    stack.publish(dst, timeout_s)


def _maps(pid: int) -> str | None:
    """The process maps of `pid`. An agent and its workers are not dumpable
    (CLOACINA-T-1252), so their maps are read with `sudo`. `None` when the
    maps cannot be read."""
    try:
        return Path(f"/proc/{pid}/maps").read_text()
    except PermissionError:
        out = subprocess.run(["sudo", "-n", "cat", f"/proc/{pid}/maps"], capture_output=True, text=True, check=False)
        return out.stdout if out.returncode == 0 else None
    except OSError:
        return None


def _has_provider_library(maps: str) -> bool:
    return any(name in maps for name in PROVIDER_LIBRARY)


def _processes_with_provider_library() -> set[int]:
    """The processes whose maps have the provider library."""
    holders = set()
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit():
            maps = _maps(int(entry.name))
            if maps and _has_provider_library(maps):
                holders.add(int(entry.name))
    return holders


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


def _check_poll_failover(
    stack: FleetStack, log: Path, agent: str, language: str, reactor: str, accumulator: str, mark: str
) -> None:
    """A polling accumulator and its reactor run on `agent` after the failover,
    from the last checkpoint."""
    moved = wait_for(
        f"the {language} polling reactor to move",
        lambda: (stack.assignment(reactor) or {}).get("epoch") == 2 and stack.assignment(reactor),
        timeout_s=60.0,
    )
    assert moved["agent"] == agent, moved
    wait_for(
        f"the {language} polling accumulator to start from its checkpoint on the second agent",
        lambda: _lines(log, RESTORED, accumulator),
        timeout_s=120.0,
    )
    wait_for(
        f"the {language} poll function to run on the second agent",
        lambda: mark in log.read_text(),
        timeout_s=60.0,
    )
    fires = wait_for(
        f"the {language} polling reactor to fire on the second agent",
        lambda: (_reactor(stack, reactor) or {}).get("fires", 0) >= 1 and _reactor(stack, reactor)["fires"],
        timeout_s=60.0,
    )
    print(
        f"  ok: the {language} polling accumulator '{accumulator}' started from its checkpoint on the "
        f"second agent at epoch 2, polled there and its reactor fired {fires} time(s)"
    )


@dataclass
class GraphLane:
    """What the steps of the lane share."""

    stack: FleetStack
    # The first agent: its log and its id.
    log_a: Path | None = None
    agent_a: str = ""
    # The second agent, from the failover on.
    log_b: Path | None = None
    agent_b: str = ""
    # The firings of the reactor before the failover.
    fired: int = 0
    # The copy of the native provider that the fixtures name.
    provider: Path | None = None


@contextmanager
def _lane() -> Iterator[GraphLane]:
    """The stack. At the end it stops each process and drops its database."""
    with FleetStack("graph-runner", 18094, 19014) as stack:
        yield GraphLane(stack)


def reactor_without_an_agent(lane: GraphLane) -> None:
    """With no agent the reactor has no owner, and an event waits."""
    stack = lane.stack
    print("  publishing demo-routing-rust")
    stack.compile_fixture("demo-routing-rust", timeout_s=1800.0)

    # The package is loaded: the reactor has a row, and no owner.
    row = wait_for("the reactor's row", lambda: stack.assignment(REACTOR))
    assert row["agent"] is None and row["epoch"] == 0, row
    # An event with no owner waits.
    assert _inject(stack, "maker_orderbook", ORDERBOOK) == 0
    assert _events(stack) == {"pending": 1}, _events(stack)
    listed = _reactor(stack)
    assert listed and listed["health"]["state"] == "unassigned", listed
    assert listed["health"]["wait_reason"]["code"] == "no_agent", listed
    assert listed["owner_agent_id"] is None and listed["epoch"] == 0, listed
    assert sorted(listed["accumulators"]) == ["maker_orderbook", "maker_pricing"], listed
    assert listed["bound_graphs"] == ["market_maker"], listed
    print("  ok: with no agent the reactor is unassigned and an event waits")


def reactor_on_the_first_agent(lane: GraphLane) -> None:
    """An agent connects: it gets the reactor at epoch 1, and its worker runs."""
    stack = lane.stack
    # Each reactor holds one slot of its agent for as long as it runs.
    log_a = lane.log_a = stack.start_agent(max_concurrency=12)
    row = wait_for("the reactor to be given to the agent", lambda: (stack.assignment(REACTOR) or {}).get("agent") and stack.assignment(REACTOR))
    assert row["epoch"] == 1, row
    lane.agent_a = row["agent"]
    wait_for("the worker of the first agent to run", lambda: "the reactor's worker runs" in log_a.read_text())
    print(f"  ok: the reactor is on {lane.agent_a} at epoch 1 and its worker runs")


def events_acked_after_a_checkpoint(lane: GraphLane) -> None:
    """Each event is acked after a stored checkpoint, and the reactor fires."""
    stack = lane.stack
    assert _inject(stack, "maker_pricing", PRICING) == 1
    wait_for("the two events to be acked", lambda: _events(stack) == {"acked": 2}, timeout_s=60.0)
    row = stack.assignment(REACTOR)
    assert row["version"] > 0 and row["size"] > 0, row
    fired = wait_for("a firing row", lambda: _firings(stack) or None, timeout_s=30.0)
    print(f"  ok: both events acked; checkpoint {row['version']} of {row['size']} bytes stored; {fired} firing(s)")


def reactor_api_and_manual_fire(lane: GraphLane) -> None:
    """The API answers from the owner's report, and a manual fire reaches the agent."""
    stack = lane.stack
    # The API, from the owner's report.
    listed = wait_for(
        "the reactor's fires in the API",
        lambda: (_reactor(stack) or {}).get("fires", 0) >= 1 and _reactor(stack),
        timeout_s=30.0,
    )
    assert listed["health"]["state"] != "unassigned" and not listed["paused"], listed
    # CLOACINA-T-1321: the list names the owner agent and the epoch.
    assert listed["owner_agent_id"] == lane.agent_a and listed["epoch"] == 1, listed
    assert listed["reported_at"] and listed["health"].get("state") != "stale", listed
    graph = stack.api("GET", "/v1/health/graphs/market_maker")
    assert graph["reactor"] == REACTOR and graph["fires"] >= 1, graph
    accumulators = {a["name"]: a for a in stack.api("GET", "/v1/health/accumulators")["items"]}
    assert accumulators["maker_pricing"]["reactor"] == REACTOR, accumulators
    assert accumulators["maker_pricing"]["events_total"] >= 1, accumulators["maker_pricing"]
    fires = stack.api("GET", f"/v1/health/reactors/{REACTOR}/fires")["items"]
    assert fires and fires[0]["ok"], fires
    # CLOACINA-T-1367: the worker's metrics come to the server's /metrics.
    counted = wait_for(
        "the reactor's fires in the server's /metrics",
        lambda: _metric_fires(stack) >= 1 and _metric_fires(stack),
        timeout_s=30.0,
    )
    print(f"  ok: the server's /metrics shows {counted:.0f} fire(s) of the reactor on the agent")
    # A manual fire goes to the agent and shows as one.
    before = listed["fires"]
    stack.api("POST", f"/v1/health/reactors/{REACTOR}/fire", {"mode": "force_fire"})
    wait_for(
        "the manual fire in the API",
        lambda: any(
            f.get("manual") for f in stack.api("GET", f"/v1/health/reactors/{REACTOR}/fires")["items"]
        ),
        timeout_s=30.0,
    )
    # CLOACINA-T-1400: the count comes with a report of the agent, so wait for it.
    counted = _wait_fires_above(stack, before, "the manual fire is not in the reactor's count")
    lane.fired = _firings(stack)
    print(
        "  ok: the API shows the reactor, its graph, accumulators and fires; a manual fire ran "
        f"({lane.fired} firings; the count went from {before} to {counted})"
    )


def pause_and_resume(lane: GraphLane) -> None:
    """A pause and a resume go to the owner agent (CLOACINA-T-1321)."""
    stack = lane.stack
    assert _reactor_command(stack, "pause") == {"type": "paused"}
    wait_for("the agent's report to say the reactor is paused", lambda: _reactor(stack)["paused"], timeout_s=30.0)
    assert _reactor_command(stack, "resume") == {"type": "resumed"}
    wait_for(
        "the agent's report to say the reactor runs again",
        lambda: not _reactor(stack)["paused"],
        timeout_s=30.0,
    )
    print("  ok: a pause and a resume on the reactor's socket reached the agent")


def python_reactor(lane: GraphLane) -> None:
    """A Python package: its reactor runs in a worker of its own on the agent."""
    stack = lane.stack
    print("  publishing demo-py-graph")
    stack.compile_fixture("demo-py-graph", timeout_s=900.0)
    wait_for(
        "the Python reactor to be given to the agent",
        lambda: (stack.assignment(PY_REACTOR) or {}).get("agent") == lane.agent_a,
    )
    wait_for(
        "the Python reactor's worker to report",
        lambda: _reactor_state(stack, PY_REACTOR) not in (
            None, "unassigned", "starting"
        ),
        timeout_s=120.0,
    )
    assert _inject(stack, "py_alpha", {"bid": 100.0, "ask": 100.5}) == 1
    py = wait_for(
        "the Python graph to fire",
        lambda: (_reactor(stack, PY_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, PY_REACTOR),
        timeout_s=60.0,
    )
    assert py["bound_graphs"] == ["demo_py_graph"], py
    print(f"  ok: the Python reactor runs on the agent and fired {py['fires']} time(s)")
    # CLOACINA-T-1534: the graph detail of a reactor on an agent has the docs.
    detail = stack.api("GET", "/v1/health/graphs/demo_py_graph")
    assert "Demo Python computation graph" in (detail.get("graph_doc") or ""), detail
    docs = {(d["kind"], d["name"]): d for d in detail["node_docs"]}
    assert "the latest bid and ask" in (docs[("accumulator", "py_alpha")]["doc_what"] or ""), docs
    assert ("reactor", PY_REACTOR) in docs, docs
    print("  ok: the graph detail of the Python graph on the agent has its docs")


def reactors_with_no_graph(lane: GraphLane) -> None:
    """A package with a reactor and no graph runs on the agent, in Python and
    in Rust (CLOACINA-T-1736)."""
    stack = lane.stack
    print("  publishing reactor-only-py and reactor-only-rust")
    stack.compile_fixture("reactor-only-py", timeout_s=900.0)
    rust = copy_package(
        FIXTURES / "reactor-only-rust", stack.home / "staged-reactor-only-rust", ignore=("target", "Cargo.lock")
    )
    # The fixture names the crates by a path from its own folder.
    replace_in_files([rust / "Cargo.toml"], {"../../../crates": str(REPO_ROOT / "crates")})
    stack.publish(rust, timeout_s=1800.0)
    for reactor, accumulator, event in (
        (PY_ONLY_REACTOR, "ro_quote", {"price": 150}),
        (RUST_ONLY_REACTOR, "beta", {"price": 150}),
    ):
        wait_for(
            f"the worker of {reactor} to report",
            lambda reactor=reactor: _reactor_state(stack, reactor) not in (
                None, "unassigned", "starting"
            ),
            timeout_s=120.0,
        )
        assert _inject(stack, accumulator, event) == 1
        fired = wait_for(
            f"{reactor} to fire",
            lambda reactor=reactor: (_reactor(stack, reactor) or {}).get("fires", 0) >= 1 and _reactor(stack, reactor),
            timeout_s=60.0,
        )
        assert fired["owner_agent_id"] == lane.agent_a and fired["bound_graphs"] == [], fired
        print(f"  ok: {reactor}, which has no graph, runs on the agent and fired {fired['fires']} time(s)")


def python_polling_accumulator(lane: GraphLane) -> None:
    """A Python polling accumulator polls in the worker of its reactor."""
    stack = lane.stack
    log_a = lane.log_a
    print("  publishing tenant-code-polling-py")
    stack.compile_fixture("tenant-code-polling-py", timeout_s=900.0)
    polled = wait_for(
        "the polled value to fire the graph",
        lambda: (_reactor(stack, POLL_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, POLL_REACTOR),
        timeout_s=180.0,
    )
    assert "TENANT_CODE_ACCUMULATOR_MARK" in log_a.read_text(), "the poll function ran in the agent's worker"
    assert "TENANT_CODE_ACCUMULATOR_MARK" not in stack.log_text("server.log")
    print(f"  ok: the Python polling accumulator polled on the agent and fired the graph {polled['fires']} time(s)")


def rust_polling_accumulators(lane: GraphLane) -> None:
    """Rust polling accumulators poll through the plugin interface (CLOACINA-T-1378)."""
    stack = lane.stack
    log_a = lane.log_a
    print("  publishing tenant-code-polling-rust")
    stack.compile_fixture("tenant-code-polling-rust", timeout_s=1800.0)
    rust_polled = wait_for(
        "the value of a Rust poll to fire the graph",
        lambda: (_reactor(stack, RUST_POLL_REACTOR) or {}).get("fires", 0) >= 1
        and _reactor(stack, RUST_POLL_REACTOR),
        timeout_s=180.0,
    )
    assert rust_polled["bound_graphs"] == ["tenant_code_polling_rs"], rust_polled
    assert RUST_POLL_MARK in log_a.read_text(), "the Rust poll function ran in the agent's worker"
    assert RUST_POLL_MARK not in stack.log_text("server.log")
    print(
        "  ok: the Rust polling accumulator polled on the agent and fired the graph "
        f"{rust_polled['fires']} time(s)"
    )
    # A poll that panics (`tc_flaky`, each odd poll) and a poll that
    # passes its time limit (`tc_slow`, the first poll, limit 1 s): the
    # next interval polls again and gives a value, in the same worker.
    wait_for(
        "the failed poll of tc_flaky in the agent's log",
        lambda: _lines(log_a, "Polling accumulator 'tc_flaky' poll failed"),
        timeout_s=60.0,
    )
    wait_for(
        "the poll of tc_slow past its limit in the agent's log",
        lambda: _lines(log_a, "Polling accumulator 'tc_slow' poll failed", "time limit of 1000 ms"),
        timeout_s=60.0,
    )
    flaky = wait_for(
        "a value of tc_flaky after its failed poll",
        lambda: stack.accumulator("tc_flaky").get("events_total", 0) >= 1 and stack.accumulator("tc_flaky"),
        timeout_s=60.0,
    )
    slow = wait_for(
        "a value of tc_slow after the poll that passed its limit",
        lambda: stack.accumulator("tc_slow").get("events_total", 0) >= 1 and stack.accumulator("tc_slow"),
        timeout_s=60.0,
    )
    assert flaky["reactor"] == RUST_POLL_REACTOR and slow["reactor"] == RUST_POLL_REACTOR, (flaky, slow)
    runs = _lines(log_a, "the reactor's worker runs", RUST_POLL_REACTOR)
    assert len(runs) == 1, f"the worker of the reactor started {len(runs)} time(s): {runs}"
    print(
        "  ok: a poll that panicked and a poll past its time limit gave no value; the next polls did "
        f"(tc_flaky {flaky['events_total']}, tc_slow {slow['events_total']} value(s)); the worker ran on"
    )


def native_reactor_member(lane: GraphLane) -> None:
    """A member of a native provider decides when its reactor fires (CLOACINA-T-1382)."""
    stack = lane.stack
    log_a = lane.log_a
    provider = lane.provider = _stage_provider(stack)
    print("  publishing tenant-code-member-rust")
    _publish_with_provider(stack, "tenant-code-member-rust", provider, timeout_s=1800.0)
    wait_for(
        "the member reactor to be given to the agent",
        lambda: (stack.assignment(MEMBER_REACTOR) or {}).get("agent") == lane.agent_a,
    )
    wait_for(
        "the member reactor's worker to report",
        lambda: _reactor_state(stack, MEMBER_REACTOR) not in (
            None, "unassigned", "starting"
        ),
        timeout_s=120.0,
    )
    # One value: the member (`required = 2`) says no. The reactor's own
    # criteria, `when_any`, would fire here.
    assert _inject(stack, "tm_alpha", {"value": 1.0}) == 1
    wait_for(
        "the member to decide with one value held",
        lambda: _lines(log_a, MEMBER_MARK, '"held": 1', '"fire": false'),
        timeout_s=60.0,
    )
    time.sleep(5.0)
    assert _reactor(stack, MEMBER_REACTOR).get("fires", 0) == 0, _reactor(stack, MEMBER_REACTOR)
    # Two values: the member says yes, and the reactor fires.
    assert _inject(stack, "tm_beta", {"value": 2.0}) == 1
    member = wait_for(
        "the member reactor to fire with two values held",
        lambda: (_reactor(stack, MEMBER_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, MEMBER_REACTOR),
        timeout_s=60.0,
    )
    assert _lines(log_a, MEMBER_MARK, '"held": 2', '"fire": true'), "the member decided the firing"
    assert member["bound_graphs"] == ["tenant_code_member"], member
    assert MEMBER_MARK not in stack.log_text("server.log")
    print(
        "  ok: the native reactor member ran in the agent's worker: no firing with one value, "
        f"{member['fires']} firing(s) with two"
    )


def python_stream_on_a_native_member(lane: GraphLane) -> None:
    """A Python stream accumulator reads from a member of the same provider."""
    stack = lane.stack
    log_a = lane.log_a
    print("  publishing tenant-code-stream-py")
    _publish_with_provider(stack, "tenant-code-stream-py", lane.provider, timeout_s=1800.0)
    stream = wait_for(
        "the values of the stream source to fire the Python graph",
        lambda: (_reactor(stack, STREAM_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, STREAM_REACTOR),
        timeout_s=240.0,
    )
    ticks = wait_for(
        "the 3 values of the stream source at the accumulator",
        lambda: stack.accumulator("tc_ticks").get("events_total", 0) >= 3 and stack.accumulator("tc_ticks"),
        timeout_s=60.0,
    )
    assert ticks["reactor"] == STREAM_REACTOR, ticks
    assert stream["bound_graphs"] == ["tenant_code_stream"], stream
    assert STREAM_MARK in log_a.read_text(), "the stream source ran in the agent's worker"
    assert STREAM_MARK not in stack.log_text("server.log")
    print(
        f"  ok: the Python stream accumulator took {ticks['events_total']} value(s) of its source in the "
        f"agent's worker and its reactor fired {stream['fires']} time(s)"
    )


def _contexts_of_runs(stack: FleetStack) -> dict[str, dict]:
    """reactor name -> the context of a completed run of the subscriber that
    it started."""
    runs = stack.api("GET", f"/v1/tenants/public/executions?workflow={SUBSCRIBER_WORKFLOW}&limit=100")["items"]
    found: dict[str, dict] = {}
    for run in runs:
        if run["status"] == "Completed":
            context = stack.api("GET", f"/v1/tenants/public/executions/{run['id']}/context")["context"]["value"]
            found.setdefault(context["reactor_name"], context)
    return found


def firings_start_a_workflow(lane: GraphLane) -> None:
    """A workflow reads the payload of each kind of source as JSON, in its
    `when` and in its context (CLOACINA-T-1727)."""
    stack = lane.stack
    print(f"  publishing {SUBSCRIBER}")
    stack.compile_fixture(SUBSCRIBER, timeout_s=900.0)
    wait_for(
        "the subscriptions of the workflow",
        lambda: stack.database.rows(
            f"select count(*) from reactor_trigger_subscriptions where workflow_name = '{SUBSCRIBER_WORKFLOW}'"
        )[0][0] == "7",
        timeout_s=60.0,
    )
    # The polling accumulators fire by themselves. The stream source has given
    # its values, and the failover step counts the events of `REACTOR`: these
    # two fire on the values they hold.
    assert _inject(stack, "py_alpha", {"bid": 100.0, "ask": 100.5}) == 1
    for reactor in (REACTOR, STREAM_REACTOR, PY_ONLY_REACTOR, RUST_ONLY_REACTOR):
        stack.api("POST", f"/v1/health/reactors/{reactor}/fire", {"mode": "force_fire"})

    reactors = {REACTOR, PY_REACTOR, POLL_REACTOR, RUST_POLL_REACTOR, STREAM_REACTOR, PY_ONLY_REACTOR, RUST_ONLY_REACTOR}
    contexts = wait_for(
        "a run of the workflow from each reactor",
        lambda: (seen := _contexts_of_runs(stack)).keys() >= reactors and seen,
        timeout_s=120.0,
    )
    assert contexts[REACTOR]["maker_pricing"] == PRICING, contexts[REACTOR]
    assert contexts[PY_REACTOR]["py_alpha"] == {"bid": 100.0, "ask": 100.5}, contexts[PY_REACTOR]
    assert contexts[POLL_REACTOR]["tc_poll"] == {"polled": True}, contexts[POLL_REACTOR]
    assert contexts[RUST_POLL_REACTOR]["tc_rate"]["source"] == "tc_rate", contexts[RUST_POLL_REACTOR]
    assert contexts[STREAM_REACTOR]["tc_ticks"]["tick"] >= 1, contexts[STREAM_REACTOR]
    assert contexts[PY_ONLY_REACTOR]["ro_quote"] == {"price": 150}, contexts[PY_ONLY_REACTOR]
    assert contexts[RUST_ONLY_REACTOR]["beta"] == {"price": 150}, contexts[RUST_ONLY_REACTOR]
    # The polling reactors would start runs for the rest of the lane.
    stack.api("POST", f"/v1/tenants/public/workflows/{SUBSCRIBER}/pause", {})
    lane.fired = _firings(stack)
    print(f"  ok: {len(contexts)} reactors started the workflow, and it read each payload as JSON")


def server_has_no_provider_library(lane: GraphLane) -> None:
    """The maps of the server do not have the provider library; those of a worker do."""
    stack = lane.stack
    if not Path("/proc/self/maps").exists():
        print("  not checked on this platform: the process maps of the server (no /proc)")
    else:
        server_maps = _maps(stack.server.pid)
        assert server_maps, f"the maps of the server {stack.server.pid} cannot be read"
        assert not _has_provider_library(server_maps), f"the server {stack.server.pid} has the provider library"
        holders = _processes_with_provider_library()
        can_sudo = subprocess.run(["sudo", "-n", "true"], capture_output=True, check=False).returncode == 0
        if holders:
            print(
                f"  ok: the provider library is in the maps of {len(holders)} worker process(es) "
                f"and not in the maps of the server ({stack.server.pid})"
            )
        elif can_sudo:
            raise AssertionError("no process has the provider library in its maps: the check reads nothing")
        else:
            print(
                "  ok: the provider library is not in the maps of the server; "
                "not checked: the maps of a worker (they need sudo)"
            )


def failover_to_the_second_agent(lane: GraphLane) -> None:
    """The first agent is killed: the reactors move at epoch 2, and no event is lost."""
    stack = lane.stack
    log_b = lane.log_b = stack.start_agent(max_concurrency=12, env=BROKEN_ENV)
    stack.agent_procs[0].kill()
    stack.agent_procs[0].wait(timeout=10)
    killed_at = time.time()
    # Injected while the reactor's owner is dead.
    _inject(stack, "maker_pricing", {"mid_price": 101.0})
    row = wait_for(
        "the reactor to move to the second agent",
        lambda: (stack.assignment(REACTOR) or {}).get("epoch") == 2 and stack.assignment(REACTOR),
        timeout_s=180.0,
    )
    assert row["agent"] and row["agent"] != lane.agent_a, row
    wait_for("the worker of the second agent to run", lambda: "the reactor's worker runs" in log_b.read_text())
    print(f"  ok: the reactor moved to {row['agent']} at epoch 2, {time.time() - killed_at:.0f} s after the kill")
    wait_for("the third event to be acked", lambda: _events(stack) == {"acked": 3}, timeout_s=60.0)
    assert _inject(stack, "maker_orderbook", {"best_bid": 101.0, "best_ask": 101.2}) == 1
    wait_for("the fourth event to be acked", lambda: _events(stack) == {"acked": 4}, timeout_s=60.0)
    wait_for(
        f"a firing on the second agent (there were {lane.fired} before the failover)",
        lambda: _firings(stack) > lane.fired and _firings(stack),
        timeout_s=30.0,
    )
    after = stack.assignment(REACTOR)
    assert after["agent"] == row["agent"] and after["epoch"] == 2, after
    listed = _reactor(stack)
    assert listed["owner_agent_id"] == row["agent"] and listed["epoch"] == 2, listed
    moved = wait_for(
        "the Python reactor to move too",
        lambda: (stack.assignment(PY_REACTOR) or {}).get("epoch") == 2 and stack.assignment(PY_REACTOR),
        timeout_s=60.0,
    )
    assert moved["agent"] == row["agent"], moved
    lane.agent_b = row["agent"]
    print(f"  ok: no event lost; {_firings(stack)} firing(s); checkpoint of {after['size']} bytes from the second agent")


def reactor_that_cannot_run_shows_the_reason(lane: GraphLane) -> None:
    """The package of a reactor does not load on the second agent: the API and
    `cloacinactl` give the reason, and the next try waits longer each time
    (CLOACINA-T-1736)."""
    stack = lane.stack
    reason = "REACTOR_ONLY_PY_BROKEN is set"

    def failed(count: int) -> dict | None:
        reactor = _reactor(stack, PY_ONLY_REACTOR) or {}
        health = reactor.get("health") or {}
        return reactor if health.get("state") == "failed" and health["failures"] >= count else None

    shown = wait_for("the third failure in the API", lambda: failed(3), timeout_s=120.0)
    assert reason in shown["health"]["error"], shown
    assert shown["owner_agent_id"] == lane.agent_b, shown
    accumulator = stack.accumulator("ro_quote")
    assert accumulator["state"] == "failed" and reason in accumulator["status"]["error"], accumulator
    _, listed, _ = cloacinactl(stack.home, "reactor", "list")
    assert "reason: " in listed and reason in listed, listed
    waits = [
        int(re.search(r"again_in_s=(\d+)", line).group(1))
        for line in _lines(lane.log_b, "the reactor's worker ended", reason)
    ]
    assert waits[:3] == [1, 2, 4], f"the waits between the tries: {waits}"
    print(f"  ok: the API and cloacinactl show why {PY_ONLY_REACTOR} does not run; the waits: {waits} s")


def polling_accumulators_after_the_failover(lane: GraphLane) -> None:
    """Each polling accumulator starts on the second agent from its checkpoint."""
    stack = lane.stack
    for language, reactor, accumulator, mark in (
        ("Python", POLL_REACTOR, "tc_poll", "TENANT_CODE_ACCUMULATOR_MARK"),
        ("Rust", RUST_POLL_REACTOR, "tc_rate", RUST_POLL_MARK),
    ):
        _check_poll_failover(stack, lane.log_b, lane.agent_b, language, reactor, accumulator, mark)


STEPS = (
    reactor_without_an_agent,
    reactor_on_the_first_agent,
    events_acked_after_a_checkpoint,
    reactor_api_and_manual_fire,
    pause_and_resume,
    python_reactor,
    reactors_with_no_graph,
    python_polling_accumulator,
    rust_polling_accumulators,
    native_reactor_member,
    python_stream_on_a_native_member,
    firings_start_a_workflow,
    server_has_no_provider_library,
    failover_to_the_second_agent,
    polling_accumulators_after_the_failover,
    reactor_that_cannot_run_shows_the_reason,
)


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
    run_steps(_lane(), STEPS)
    print_final_success("graph runner e2e passed")
