"""Fleet e2e test of a Kafka source in the graph runner (CLOACINA-T-1323,
CLOACINA-A-0024 decision 4).

One live stack from `harness/fleet_stack.py` and the Kafka broker of the dev
services (`angreal services up`, container `cloacina-kafka`, port 9092). The
fixture `demo-kafka-stream-rust` has a reactor whose accumulator `kafka_alpha`
reads a topic through the bundled native provider `cloacina-provider-kafka`.
The test gives the fixture a topic and a consumer group of its own.

1. The package loads on a server that runs no tenant code: the server opens
   no provider, and the reactor runs in a worker of the agent, which does.
2. Messages produced before the agent started are read. The consumer group's
   committed offset reaches their count only through stored checkpoints: the
   provider commits nothing by itself.
3. A second agent connects and the first is killed. Messages produced while
   the reactor has no live owner are read by the second agent from the
   committed offset: it reads those and no message twice or never.

The broker name of the fixture (`{{ KAFKA_BROKER }}`) resolves in the worker,
from the agent's `CLOACINA_VAR_KAFKA_BROKER`.

Run with: `angreal test e2e graph-runner-kafka`.
"""

import json
import os
import subprocess
import time

import angreal  # type: ignore
from harness.fleet_stack import FleetStack
from harness.output import print_final_success, print_section_header
from harness.paths import REPO_ROOT
from harness.waits import wait_for

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

BROKER = "localhost:9092"
BROKER_CONTAINER = "cloacina-kafka"
REACTOR = "demo_kafka_rx"
ACCUMULATOR = "kafka_alpha"
STARTED = "provider-backed stream accumulator started"


def _kafka(tool: str, *args: str, stdin: str | None = None) -> str:
    """Run a Kafka command line tool in the broker's container."""
    done = subprocess.run(
        ["docker", "exec", "-i", BROKER_CONTAINER, f"/opt/kafka/bin/{tool}", "--bootstrap-server", BROKER, *args],
        input=stdin,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert done.returncode == 0, f"{tool} {' '.join(args)}: {done.stderr[-400:]}"
    return done.stdout


def _produce(topic: str, first: int, count: int) -> None:
    lines = "".join(json.dumps({"value": float(n)}) + "\n" for n in range(first, first + count))
    _kafka("kafka-console-producer.sh", "--topic", topic, stdin=lines)


def _committed(group: str, topic: str) -> int | None:
    """The committed offset of the group on partition 0 of the topic. None:
    the group has committed nothing."""
    done = subprocess.run(
        ["docker", "exec", BROKER_CONTAINER, "/opt/kafka/bin/kafka-consumer-groups.sh",
         "--bootstrap-server", BROKER, "--describe", "--group", group, "--offsets"],
        capture_output=True, text=True, timeout=120, check=False,
    )
    for line in done.stdout.splitlines():
        cols = line.split()
        # GROUP TOPIC PARTITION CURRENT-OFFSET LOG-END-OFFSET LAG ...
        if len(cols) >= 4 and cols[0] == group and cols[1] == topic and cols[3].isdigit():
            return int(cols[3])
    return None


def _events(stack: FleetStack) -> int | None:
    """How many events the accumulator took, as its owner reports."""
    return stack.accumulator(ACCUMULATOR).get("events_total")


@test()
@e2e()
@angreal.command(
    name="graph-runner-kafka",
    about="fleet e2e: a Kafka source runs in the graph runner and commits offsets only after stored checkpoints",
    when_to_use=[
        "checking that a package with a native stream provider loads on a server",
        "checking that Kafka offsets are committed from stored checkpoints",
        "checking that a new owner reads on from the committed offset",
    ],
    when_not_to_use=["unit testing", "running without docker", "running without the dev Kafka broker"],
)
def graph_runner_kafka():
    print_section_header("graph runner: a Kafka source, with failover")
    probe = subprocess.run(
        ["docker", "exec", BROKER_CONTAINER, "/opt/kafka/bin/kafka-broker-api-versions.sh",
         "--bootstrap-server", BROKER],
        capture_output=True, text=True, timeout=60, check=False,
    )
    assert probe.returncode == 0, (
        f"no Kafka broker in the container {BROKER_CONTAINER}: start the dev services (angreal services up)"
    )
    run = int(time.time())
    topic = f"graph-runner-kafka-{run}"
    group = f"graph-runner-kafka-{run}"
    _kafka("kafka-topics.sh", "--create", "--topic", topic, "--partitions", "1", "--replication-factor", "1")
    _produce(topic, 0, 5)
    print(f"  ok: topic {topic} holds 5 messages")

    agent_env = {"CLOACINA_VAR_KAFKA_BROKER": BROKER}
    with FleetStack("graph-runner-kafka", 18096, 19016) as stack:
        print("  publishing demo-kafka-stream-rust")
        stack.compile_fixture(
            "demo-kafka-stream-rust",
            timeout_s=2400.0,
            replace={
                'topic = "demo.kafka.stream"': f'topic = "{topic}"',
                'group = "demo-kafka-stream-rust-group"': f'group = "{group}"',
            },
        )
        row = wait_for("the reactor's row", lambda: stack.assignment(REACTOR))
        assert row["agent"] is None, row
        assert _committed(group, topic) is None, "the group committed before any agent ran"
        print("  ok: the package with a native stream provider loaded on the server")

        # 1 and 2. An agent: the worker opens the provider and reads the topic.
        log_a = stack.start_agent(max_concurrency=4, env=agent_env)
        row = wait_for(
            "the reactor to be given to the agent",
            lambda: (stack.assignment(REACTOR) or {}).get("agent") and stack.assignment(REACTOR),
        )
        agent_a = row["agent"]
        wait_for("the provider to start in the worker", lambda: STARTED in log_a.read_text(), timeout_s=180.0)
        assert STARTED not in stack.log_text("server.log"), "the server opened the native provider"
        wait_for("the 5 messages to be taken", lambda: (_events(stack) or 0) >= 5, timeout_s=120.0)
        wait_for("the committed offset to reach 5", lambda: _committed(group, topic) == 5, timeout_s=120.0)
        row = stack.assignment(REACTOR)
        assert row["version"] > 0, row
        print(f"  ok: {agent_a} took 5 messages; offset 5 is committed after checkpoint {row['version']}")

        # 3. Failover. The messages of the gap are read from the committed offset.
        log_b = stack.start_agent(max_concurrency=4, env=agent_env)
        stack.agent_procs[0].kill()
        stack.agent_procs[0].wait(timeout=10)
        killed_at = time.time()
        _produce(topic, 5, 5)
        row = wait_for(
            "the reactor to move to the second agent",
            lambda: (stack.assignment(REACTOR) or {}).get("epoch") == 2 and stack.assignment(REACTOR),
            timeout_s=240.0,
        )
        assert row["agent"] and row["agent"] != agent_a, row
        wait_for("the provider to start in the second worker", lambda: STARTED in log_b.read_text(), timeout_s=180.0)
        wait_for("the committed offset to reach 10", lambda: _committed(group, topic) == 10, timeout_s=240.0)
        taken = _events(stack)
        assert taken == 5, f"the second owner took {taken} messages, not the 5 after the committed offset"
        print(
            f"  ok: {row['agent']} took the 5 messages of the gap from offset 5, "
            f"{time.time() - killed_at:.0f} s after the kill; offset 10 is committed"
        )

    # 4. The tests of the provider in the core crate, with this broker: the
    # two commit modes (CLOACINA-T-1381), the place in the consumer group that
    # a stopped source gives up (CLOACINA-T-1402), and a rebalance with events
    # that are not stored (CLOACINA-T-1794). No other job runs them
    # with a broker, so this lane does. CLOACINA_KAFKA_REQUIRED makes a
    # missing broker a failure, not a skip.
    names = [
        "each_commit_mode_commits_as_it_says",
        "a_full_kafka_source_leaves_its_group_at_shutdown",
        "a_rebalance_gives_each_event_that_is_not_stored_to_the_new_owner",
    ]
    done = subprocess.run(
        ["cargo", "test", "-p", "cloacina", "--features", "constructors-wasm",
         "--test", "constructor_provider_kafka_native", "--", *names, "--exact", "--nocapture"],
        cwd=REPO_ROOT,
        env={**os.environ, "CLOACINA_KAFKA_BROKER": BROKER, "CLOACINA_KAFKA_REQUIRED": "1"},
        capture_output=True,
        text=True,
        timeout=2400,
        check=False,
    )
    text = done.stdout + done.stderr
    assert done.returncode == 0 and f"test result: ok. {len(names)} passed" in text, text[-3000:]
    for line in text.splitlines():
        if line.startswith("ok: "):
            print(f"  {line}")
    print("  ok: the commit modes `auto` and `after_stored` commit as they say")
    print("  ok: a stopped source behind a full accumulator leaves its consumer group")
    print("  ok: a rebalance loses no event that is not stored")

    print_final_success("graph runner Kafka e2e passed")
