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

6. A Rust package with polling accumulators (`tenant-code-polling-rust`,
   CLOACINA-T-1378): the worker of its reactor runs each poll function
   through the package's plugin interface, and the values fire the graph. A
   poll that panics and a poll that passes its time limit do not stop the
   worker: the next interval polls again. After the failover the Python and
   the Rust polling accumulators start from their checkpoint on the second
   agent and poll there.

7. A reactor that a member of a native provider runs
   (`tenant-code-member-rust`, CLOACINA-T-1382): the member decides in the
   worker when the reactor fires. One value does not fire it; two do. A
   Python stream accumulator on a member of the same provider
   (`tenant-code-stream-py`): the source runs in the worker and its values
   fire the graph. The server runs neither member, and on Linux its process
   maps do not have the provider library.

The owner and the epoch of the reactor are read with `psql`, and checked
against what the API shows.

Run with: `angreal test e2e graph-runner`.
"""

import base64
import json
import os
import shutil
import socket
import subprocess
import time
import urllib.parse
import urllib.request
from pathlib import Path

import angreal  # type: ignore

from .._utils import print_final_success, print_section_header
from ._fleet_stack import DB_URL, FleetStack
from .compiler import FIXTURES, REPO_ROOT, _poll_build_status, _stage_fixture, _upload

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
    with urllib.request.urlopen(f"{stack.server_url}/metrics", timeout=10) as resp:
        text = resp.read().decode()
    return sum(
        float(line.rsplit(" ", 1)[1])
        for line in text.splitlines()
        if line.startswith("cloacina_reactor_fires_total{") and f'reactor="{REACTOR}"' in line
    )


def _lines(log, *parts: str) -> list[str]:
    """The lines of a log file that have each of `parts`."""
    return [line for line in log.read_text().splitlines() if all(part in line for part in parts)]


def _accumulator(stack: FleetStack, name: str) -> dict:
    items = stack.api("GET", "/v1/health/accumulators")["items"]
    return next((a for a in items if a["name"] == name), {})


def _stage_provider(stack: FleetStack) -> Path:
    """A copy of the native provider fixture with the paths of this checkout
    in its Cargo.toml. The compiler builds a copy of a bundled provider, so
    the crate cannot name the cloacina crates by a relative path."""
    dst = stack.home / f"staged-{PROVIDER}"
    shutil.copytree(
        REPO_ROOT / "examples" / "constructor-contract" / PROVIDER,
        dst,
        ignore=shutil.ignore_patterns("target", "Cargo.lock"),
    )
    cargo_toml = dst / "Cargo.toml"
    cargo_toml.write_text(cargo_toml.read_text().replace("__WORKSPACE__", str(REPO_ROOT)))
    return dst


def _publish_with_provider(stack: FleetStack, fixture: str, provider: Path, timeout_s: float) -> None:
    """Publish a fixture that names the staged provider, and wait for its
    build. A Rust fixture names it as a dependency in `Cargo.toml` (the
    compiler bundles the provider of a `from = ..` reference from there); a
    Python fixture names it in `[metadata.providers]` of `package.toml`."""
    if (FIXTURES / fixture / "Cargo.toml").exists():
        dst = _stage_fixture(stack.home, fixture)
        named_in = dst / "Cargo.toml"
    else:
        dst = stack.home / f"staged-{fixture}"
        shutil.copytree(FIXTURES / fixture, dst)
        named_in = dst / "package.toml"
    text = named_in.read_text()
    assert PROVIDER_PATH_MARK in text, f"{fixture}/{named_in.name} has no {PROVIDER_PATH_MARK}"
    named_in.write_text(text.replace(PROVIDER_PATH_MARK, str(provider)))
    pkg_id = _upload(stack.home, dst)
    body = _poll_build_status(stack.home, pkg_id, {"success", "failed"}, timeout_s=timeout_s)
    assert body.get("build_status") == "success", body


def _maps(pid: int) -> str | None:
    """The process maps of `pid`. An agent and its workers are not dumpable
    (CLOACINA-T-1252), so their maps are read with `sudo`. `None` when the
    maps cannot be read."""
    try:
        return Path(f"/proc/{pid}/maps").read_text()
    except PermissionError:
        out = subprocess.run(["sudo", "-n", "cat", f"/proc/{pid}/maps"], capture_output=True, text=True)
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
        # Each reactor holds one slot of its agent for as long as it runs.
        log_a = stack.start_agent(max_concurrency=8)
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
        # CLOACINA-T-1400: the count comes with a report of the agent, so wait for it.
        counted = _wait_fires_above(stack, before, "the manual fire is not in the reactor's count")
        fired = _firings()
        print(
            "  ok: the API shows the reactor, its graph, accumulators and fires; a manual fire ran "
            f"({fired} firings; the count went from {before} to {counted})"
        )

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
        # CLOACINA-T-1534: the graph detail of a reactor on an agent has the docs.
        detail = stack.api("GET", "/v1/health/graphs/demo_py_graph")
        assert "Demo Python computation graph" in (detail.get("graph_doc") or ""), detail
        docs = {(d["kind"], d["name"]): d for d in detail["node_docs"]}
        assert "the latest bid and ask" in (docs[("accumulator", "py_alpha")]["doc_what"] or ""), docs
        assert ("reactor", PY_REACTOR) in docs, docs
        print("  ok: the graph detail of the Python graph on the agent has its docs")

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

        # 6. Rust polling accumulators (CLOACINA-T-1378): each poll function
        # runs in the worker of the reactor, through the plugin interface.
        print("  publishing tenant-code-polling-rust")
        stack.compile_fixture("tenant-code-polling-rust", timeout_s=1800.0)
        rust_polled = _wait(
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
        _wait(
            "the failed poll of tc_flaky in the agent's log",
            lambda: _lines(log_a, "Polling accumulator 'tc_flaky' poll failed"),
            timeout_s=60.0,
        )
        _wait(
            "the poll of tc_slow past its limit in the agent's log",
            lambda: _lines(log_a, "Polling accumulator 'tc_slow' poll failed", "time limit of 1000 ms"),
            timeout_s=60.0,
        )
        flaky = _wait(
            "a value of tc_flaky after its failed poll",
            lambda: _accumulator(stack, "tc_flaky").get("events_total", 0) >= 1 and _accumulator(stack, "tc_flaky"),
            timeout_s=60.0,
        )
        slow = _wait(
            "a value of tc_slow after the poll that passed its limit",
            lambda: _accumulator(stack, "tc_slow").get("events_total", 0) >= 1 and _accumulator(stack, "tc_slow"),
            timeout_s=60.0,
        )
        assert flaky["reactor"] == RUST_POLL_REACTOR and slow["reactor"] == RUST_POLL_REACTOR, (flaky, slow)
        runs = _lines(log_a, "the reactor's worker runs", RUST_POLL_REACTOR)
        assert len(runs) == 1, f"the worker of the reactor started {len(runs)} time(s): {runs}"
        print(
            "  ok: a poll that panicked and a poll past its time limit gave no value; the next polls did "
            f"(tc_flaky {flaky['events_total']}, tc_slow {slow['events_total']} value(s)); the worker ran on"
        )

        # 7. A reactor that a native provider member runs (CLOACINA-T-1382).
        provider = _stage_provider(stack)
        print("  publishing tenant-code-member-rust")
        _publish_with_provider(stack, "tenant-code-member-rust", provider, timeout_s=1800.0)
        _wait(
            "the member reactor to be given to the agent",
            lambda: (_assignment(MEMBER_REACTOR) or {}).get("agent") == agent_a,
        )
        _wait(
            "the member reactor's worker to report",
            lambda: (_reactor(stack, MEMBER_REACTOR) or {}).get("health") not in (
                None, {"state": "unassigned"}, {"state": "starting"}
            ),
            timeout_s=120.0,
        )
        # One value: the member (`required = 2`) says no. The reactor's own
        # criteria, `when_any`, would fire here.
        assert _inject(stack, "tm_alpha", {"value": 1.0}) == 1
        _wait(
            "the member to decide with one value held",
            lambda: _lines(log_a, MEMBER_MARK, '"held": 1', '"fire": false'),
            timeout_s=60.0,
        )
        time.sleep(5.0)
        assert _reactor(stack, MEMBER_REACTOR).get("fires", 0) == 0, _reactor(stack, MEMBER_REACTOR)
        # Two values: the member says yes, and the reactor fires.
        assert _inject(stack, "tm_beta", {"value": 2.0}) == 1
        member = _wait(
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

        # A Python stream accumulator on a native provider member.
        print("  publishing tenant-code-stream-py")
        _publish_with_provider(stack, "tenant-code-stream-py", provider, timeout_s=1800.0)
        stream = _wait(
            "the values of the stream source to fire the Python graph",
            lambda: (_reactor(stack, STREAM_REACTOR) or {}).get("fires", 0) >= 1 and _reactor(stack, STREAM_REACTOR),
            timeout_s=240.0,
        )
        ticks = _wait(
            "the 3 values of the stream source at the accumulator",
            lambda: _accumulator(stack, "tc_ticks").get("events_total", 0) >= 3 and _accumulator(stack, "tc_ticks"),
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

        # The server loads neither member: its process maps do not have the
        # provider library, and the maps of a worker have.
        if not Path("/proc/self/maps").exists():
            print("  not checked on this platform: the process maps of the server (no /proc)")
        else:
            server_maps = _maps(stack._server.pid)
            assert server_maps, f"the maps of the server {stack._server.pid} cannot be read"
            assert not _has_provider_library(server_maps), f"the server {stack._server.pid} has the provider library"
            holders = _processes_with_provider_library()
            can_sudo = subprocess.run(["sudo", "-n", "true"], capture_output=True).returncode == 0
            if holders:
                print(
                    f"  ok: the provider library is in the maps of {len(holders)} worker process(es) "
                    f"and not in the maps of the server ({stack._server.pid})"
                )
            elif can_sudo:
                raise AssertionError("no process has the provider library in its maps: the check reads nothing")
            else:
                print(
                    "  ok: the provider library is not in the maps of the server; "
                    "not checked: the maps of a worker (they need sudo)"
                )

        # 3. Failover: a second agent, the first is killed.
        log_b = stack.start_agent(max_concurrency=8)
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
        _wait(
            f"a firing on the second agent (there were {fired} before the failover)",
            lambda: _firings() > fired and _firings(),
            timeout_s=30.0,
        )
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

        # CLOACINA-T-1378: across the failover a Rust polling accumulator
        # behaves as a Python one. Each starts on the second agent from the
        # last value in the checkpoint, and polls there.
        for language, reactor, accumulator, mark in (
            ("Python", POLL_REACTOR, "tc_poll", "TENANT_CODE_ACCUMULATOR_MARK"),
            ("Rust", RUST_POLL_REACTOR, "tc_rate", RUST_POLL_MARK),
        ):
            moved = _wait(
                f"the {language} polling reactor to move",
                lambda: (_assignment(reactor) or {}).get("epoch") == 2 and _assignment(reactor),
                timeout_s=60.0,
            )
            assert moved["agent"] == row["agent"], moved
            _wait(
                f"the {language} polling accumulator to start from its checkpoint on the second agent",
                lambda: _lines(log_b, RESTORED, accumulator),
                timeout_s=120.0,
            )
            _wait(
                f"the {language} poll function to run on the second agent",
                lambda: mark in log_b.read_text(),
                timeout_s=60.0,
            )
            fires = _wait(
                f"the {language} polling reactor to fire on the second agent",
                lambda: (_reactor(stack, reactor) or {}).get("fires", 0) >= 1 and _reactor(stack, reactor)["fires"],
                timeout_s=60.0,
            )
            print(
                f"  ok: the {language} polling accumulator '{accumulator}' started from its checkpoint on the "
                f"second agent at epoch 2, polled there and its reactor fired {fires} time(s)"
            )

    print_final_success("graph runner e2e passed")
