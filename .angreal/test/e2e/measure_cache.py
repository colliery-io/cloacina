"""Fill an agent's cache for the manual measurement job (CLOACINA-T-1132,
CLOACINA-T-1160).

One live stack from `_fleet_stack.py` and one agent with its own cache folder.
Each fixture is published through the API and built by the compiler, then run
once on the agent, so the agent's cache holds what the compiler made: the
library, the source archive, the vendored set and the staged providers. The
command then writes the paths of those files, and the names the tests need,
as `NAME=value` lines (the format of `$GITHUB_ENV`). The measurement tests
read them; the stack is stopped before they run.

| Fixture | Run | Variables |
|---|---|---|
| `fleet-workers-rust` | its workflow | `CLOACINA_AGENT_TEST_TASK_LIB`, `CLOACINA_AGENT_TEST_TASK` (task `quick`) |
| `demo-routing-rust` | its reactor, fired by hand | `CLOACINA_AGENT_TEST_GRAPH_LIB`, `_GRAPH_RX`, `_GRAPH_CACHE` |
| `demo-constructor-rust` | its workflow | `CLOACINA_AGENT_TEST_CONSTRUCTOR_LIB`, `_PROVIDERS`, `_TASK` (node `reader`) |
| `measure-datastack-py` | its workflow | `CLOACINA_AGENT_TEST_DATASTACK_ARCHIVE`, `_VENDOR`, `_TASK` |
| `demo-kafka-stream-rust` (`--kafka`) | its reactor, fired by hand | `CLOACINA_AGENT_TEST_KAFKA_LIB`, `_PROVIDERS`, `_RX` |

Set `CLOACINA_E2E_PROFILE=release` for release binaries and
`CLOACINA_E2E_DATABASE_URL` for a database that is already up. With `--kafka`
the server gets `CLOACINA_VAR_KAFKA_BROKER` from `--kafka-broker`.

Run with: `angreal test e2e measure-cache --env-file <file>`.
"""

import json
import time
import urllib.error
from pathlib import Path

import angreal  # type: ignore

from .._utils import print_final_success, print_section_header
from ._fleet_stack import FleetStack
from .compiler import _poll_execution_status, _poll_run_workflow

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

TERMINAL = {"Completed", "Failed", "Cancelled"}
ROUTING_RX = "market_maker_reactor"
ROUTING_INPUTS = {
    "orderbook": {"best_bid": 100.0, "best_ask": 100.1},
    "pricing": {"mid_price": 100.05},
}
KAFKA_RX = "demo_kafka_rx"


def _entries(cache: Path) -> set[str]:
    return {p.name for p in cache.iterdir()} if cache.exists() else set()


def _wait_new(cache: Path, before: set[str], want, what: str, timeout_s: float = 300.0) -> set[str]:
    """Wait until the cache has new entries that satisfy `want`; return them."""
    deadline = time.time() + timeout_s
    new: set[str] = set()
    while time.time() < deadline:
        new = _entries(cache) - before
        if want(new):
            return new
        time.sleep(1.0)
    raise AssertionError(f"the agent cache got no {what} within {timeout_s:.0f} s; new entries: {sorted(new)}")


def _library(cache: Path, new: set[str]) -> tuple[Path, str]:
    """The library among the new entries, and its digest."""
    for name in sorted(new):
        digest, _, ext = name.partition(".")
        if ext in ("so", "dylib", "dll") and not name.endswith(".tmp"):
            return cache / name, digest
    raise AssertionError(f"no library among {sorted(new)}")


def _has_library(new: set[str]) -> bool:
    return any(n.split(".", 1)[-1] in ("so", "dylib", "dll") for n in new)


def _run_workflow(stack: FleetStack, workflow: str) -> list[dict]:
    execution_id = _poll_run_workflow(stack.home, workflow, timeout_s=300.0)
    status = _poll_execution_status(stack.home, execution_id, TERMINAL, timeout_s=900.0)
    time.sleep(1.0)
    tasks = stack.tasks(execution_id)
    print(f"  {workflow}: execution {status}; tasks {[(t['task_name'], t['status']) for t in tasks]}")
    return tasks


def _task_name(tasks: list[dict], short: str) -> str:
    for t in tasks:
        if t["task_name"].split("::")[-1] == short:
            return t["task_name"]
    raise AssertionError(f"no task {short!r} in {[t['task_name'] for t in tasks]}")


def _fire(stack: FleetStack, reactor: str, inputs: dict, timeout_s: float = 300.0) -> None:
    """Fire a reactor by hand once the server has loaded it."""
    deadline = time.time() + timeout_s
    last = ""
    while time.time() < deadline:
        try:
            stack.api("POST", f"/v1/health/reactors/{reactor}/fire", {"mode": "fire_with", "inputs": inputs})
            print(f"  ok: fired {reactor}")
            return
        except urllib.error.HTTPError as exc:
            last = f"HTTP {exc.code}: {exc.read().decode(errors='replace')}"
        except Exception as exc:
            last = str(exc)
        time.sleep(2.0)
    raise AssertionError(f"reactor {reactor} could not be fired within {timeout_s:.0f} s; last: {last}")


@test()
@e2e()
@angreal.command(
    name="measure-cache",
    about="fill an agent's cache with compiled fixtures for the manual measurement job",
    when_to_use=[
        "preparing the inputs of the measurement tests job_cost_by_kind and firing_paths_cost",
    ],
    when_not_to_use=["unit testing", "running without a database"],
)
@angreal.argument(name="env_file", long="env-file", required=True, takes_value=True,
                  help="Write NAME=value lines for the measurement tests to this file")
@angreal.argument(name="kafka", long="kafka", takes_value=False, is_flag=True,
                  help="Also publish demo-kafka-stream-rust and fire it (needs a Kafka broker)")
@angreal.argument(name="kafka_broker", long="kafka-broker", default_value="localhost:9092",
                  help="The Kafka broker of the server (default localhost:9092)")
def measure_cache(env_file, kafka=False, kafka_broker="localhost:9092"):
    print_section_header("fill an agent cache for the measurement job")
    server_env = {"CLOACINA_VAR_KAFKA_BROKER": kafka_broker} if kafka else {}
    found: dict[str, str] = {}
    with FleetStack("measure-cache", 18090, 19010, server_env=server_env) as stack:
        cache = stack.home / "agent-cache"
        fixtures = ["fleet-workers-rust", "demo-routing-rust", "demo-constructor-rust", "measure-datastack-py"]
        if kafka:
            fixtures.append("demo-kafka-stream-rust")
        for fixture in fixtures:
            print(f"  publishing {fixture}")
            stack.compile_fixture(fixture, timeout_s=1800.0)
        stack.start_agent(max_concurrency=4, env={"CLOACINA_AGENT_CACHE_DIR": str(cache)})

        # A Rust task.
        before = _entries(cache)
        tasks = _run_workflow(stack, "fleet_workers_workflow")
        lib, _ = _library(cache, _wait_new(cache, before, _has_library, "library"))
        found["CLOACINA_AGENT_TEST_TASK_LIB"] = str(lib)
        found["CLOACINA_AGENT_TEST_TASK"] = _task_name(tasks, "quick")

        # A Rust graph firing.
        before = _entries(cache)
        _fire(stack, ROUTING_RX, ROUTING_INPUTS)
        lib, _ = _library(cache, _wait_new(cache, before, _has_library, "library"))
        found["CLOACINA_AGENT_TEST_GRAPH_LIB"] = str(lib)
        found["CLOACINA_AGENT_TEST_GRAPH_RX"] = ROUTING_RX
        found["CLOACINA_AGENT_TEST_GRAPH_CACHE"] = json.dumps(ROUTING_INPUTS)

        # A constructor node: the library and the providers the compiler built
        # to WASM and bundled.
        before = _entries(cache)
        tasks = _run_workflow(stack, "constructor_demo")
        new = _wait_new(
            cache, before,
            lambda n: _has_library(n) and any(e.startswith("providers-") for e in n),
            "library and providers",
        )
        lib, digest = _library(cache, new)
        found["CLOACINA_AGENT_TEST_CONSTRUCTOR_LIB"] = str(lib)
        found["CLOACINA_AGENT_TEST_CONSTRUCTOR_PROVIDERS"] = str(cache / f"providers-{digest}")
        found["CLOACINA_AGENT_TEST_CONSTRUCTOR_TASK"] = _task_name(tasks, "reader")

        # A Python task with a data stack: the source archive and the set
        # the compiler vendored.
        before = _entries(cache)
        tasks = _run_workflow(stack, "measure_datastack_py")
        new = _wait_new(
            cache, before,
            lambda n: any(e.startswith("pysrc-") and e.endswith(".cloacina") for e in n)
            and any(e.startswith("pyvendor-") for e in n),
            "source archive and vendored set",
        )
        found["CLOACINA_AGENT_TEST_DATASTACK_ARCHIVE"] = str(
            cache / next(e for e in sorted(new) if e.startswith("pysrc-") and e.endswith(".cloacina"))
        )
        found["CLOACINA_AGENT_TEST_DATASTACK_VENDOR"] = str(
            cache / next(e for e in sorted(new) if e.startswith("pyvendor-"))
        )
        found["CLOACINA_AGENT_TEST_DATASTACK_TASK"] = _task_name(tasks, "summarize")

        # The Kafka graph: the library and the bundled native Kafka provider.
        if kafka:
            before = _entries(cache)
            _fire(stack, KAFKA_RX, {"kafka_alpha": {"value": 1.0}})
            new = _wait_new(
                cache, before,
                lambda n: _has_library(n) and any(e.startswith("providers-") for e in n),
                "library and providers",
            )
            lib, digest = _library(cache, new)
            found["CLOACINA_AGENT_TEST_KAFKA_LIB"] = str(lib)
            found["CLOACINA_AGENT_TEST_KAFKA_PROVIDERS"] = str(cache / f"providers-{digest}")
            found["CLOACINA_AGENT_TEST_KAFKA_RX"] = KAFKA_RX

        # The agent ends its last unpack before the stack stops it.
        time.sleep(5.0)

    Path(env_file).write_text("".join(f"{k}={v}\n" for k, v in found.items()))
    for k, v in found.items():
        print(f"  {k}={v}")
    print_final_success("agent cache filled")
