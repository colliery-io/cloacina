"""The chapter "Reactors" (CLOACINA-T-1393): its rules on the recorded
snapshot and on changed copies of it, the reactor's fixture, the broker's
manifests, the consumer group reader, and the kill of a reactor's owner in
the disturbance schedule. Nothing here reaches a server or a cluster."""

from __future__ import annotations

import importlib.util
import json
import os
import sys
import tempfile
import types
import unittest

from suite import disturb, engine, redpanda, rules, sources, workload
from suite.rules import reactors
from suite.tests.test_disturb import FakeApi, FakeKubectl, Setup

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
ROOT = HERE
for _ in range(5):
    ROOT = os.path.dirname(ROOT)
FIXTURE = os.path.join(ROOT, "examples", "fixtures", workload.REACTOR_PACKAGE)

RULES = ("reactors.every_event", "reactors.no_lost_firing", "reactors.committed_offset",
         "reactors.stale_epoch")


def healthy():
    return sources.read_snapshot(HEALTHY)


def judge(data):
    registry = rules.load()
    snapshot = engine.Snapshot(data)
    return {rule.id: rule.judge(snapshot) for rule in registry.rules if rule.id in RULES}


def tenant(data, name):
    return data["tenants"][name]


def drop_firing(data, name, ident):
    rows = tenant(data, name)["db"]["reactor_firings"]["rows"]
    tenant(data, name)["db"]["reactor_firings"]["rows"] = [r for r in rows if ident not in r["payload"]]


def drop_mark(data, name, ident):
    rows = tenant(data, name)["logs"]["reactor_marks"]["rows"]
    tenant(data, name)["logs"]["reactor_marks"]["rows"] = [r for r in rows if ident not in r["text"]]


# --- the fixture -----------------------------------------------------------------


class FakeBuilder:
    def __init__(self, name, reactor=None, graph=None):
        self.name, self.reactor, self.graph = name, reactor, graph

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        return False


def fake_cloaca(registered):
    module = types.ModuleType("cloaca")

    def keep(kind):
        def decorate(fn):
            registered.setdefault(kind, []).append(fn)
            return fn
        return decorate

    module.passthrough_accumulator = keep("passthrough")
    module.polling_accumulator = lambda **kwargs: keep(f"polling {kwargs.get('interval')}")
    module.reactor = lambda **kwargs: (registered.setdefault("reactor", []).append(kwargs)
                                       or (lambda cls: cls))
    module.node = keep("node")

    def builder(name, reactor=None, graph=None):
        made = FakeBuilder(name, reactor, graph)
        registered.setdefault("graph", []).append(made)
        return made

    module.ComputationGraphBuilder = builder
    return module


def load_graph():
    registered = {}
    path = os.path.join(FIXTURE, "workflow", "standing_reactor", "graph.py")
    saved = sys.modules.get("cloaca")
    sys.modules["cloaca"] = fake_cloaca(registered)
    no_bytecode, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec = importlib.util.spec_from_file_location("fixture_standing_reactor", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = no_bytecode
        if saved is None:
            del sys.modules["cloaca"]
        else:
            sys.modules["cloaca"] = saved
    return module, registered


class FixtureTest(unittest.TestCase):
    def test_the_fixture_and_the_description_agree(self):
        graph, registered = load_graph()
        self.assertEqual(graph.GRAPH, workload.REACTOR_GRAPH)
        self.assertEqual(graph.REACTOR, workload.REACTOR)
        self.assertEqual(graph.EVENTS, workload.REACTOR_EVENTS)
        self.assertEqual(graph.POLLED, workload.REACTOR_POLLED)
        self.assertEqual(graph.MARK, workload.REACTOR_MARK)
        self.assertEqual(graph.POLL_INTERVAL, f"{workload.REACTOR_POLL_SECONDS}s")
        self.assertEqual(registered["reactor"], [{"name": workload.REACTOR, "mode": "when_any",
                                                  "accumulators": [workload.REACTOR_EVENTS,
                                                                   workload.REACTOR_POLLED]}])
        self.assertEqual([fn.__name__ for fn in registered["passthrough"]], [workload.REACTOR_EVENTS])
        self.assertEqual([fn.__name__ for fn in registered["polling 60s"]], [workload.REACTOR_POLLED])
        self.assertEqual(registered["graph"][0].graph,
                         {"record": {"inputs": [workload.REACTOR_EVENTS, workload.REACTOR_POLLED]}})

    def test_the_manifest_names_the_kafka_source_and_its_variables(self):
        with open(os.path.join(FIXTURE, "package.toml"), encoding="utf-8") as handle:
            manifest = handle.read()
        for line in ('graph_name = "standing_reactor"', 'input_strategy = "sequential"',
                     'reaction_mode = "when_any"', 'entry_module = "standing_reactor.graph"',
                     f'name = "{workload.REACTOR_EVENTS}"', 'accumulator_type = "stream"',
                     'provider = "cloacina-provider-kafka"', 'constructor = "kafka_source"',
                     'broker = "{{ KAFKA_BROKER }}"', 'topic = "{{ STANDING_REACTOR_TOPIC }}"',
                     'group = "{{ STANDING_REACTOR_GROUP }}"',
                     'path = "__WORKSPACE__/providers/cloacina-provider-kafka"'):
            self.assertIn(line, manifest)
        # Each `{{ NAME }}` is a variable the agents get.
        env = workload.tenant_env("team_a", "cloacina-bdd-standing")
        for name in ("KAFKA_BROKER", "STANDING_REACTOR_TOPIC", "STANDING_REACTOR_GROUP"):
            self.assertIn(f"CLOACINA_VAR_{name}", env)
        self.assertEqual(env["CLOACINA_VAR_KAFKA_BROKER"],
                         "standing-redpanda.cloacina-bdd-standing.svc.cluster.local:9092")

    def test_a_firing_prints_a_mark_the_checker_reads(self):
        graph, registered = load_graph()
        record = next(fn for fn in registered["node"] if fn.__name__ == "record")
        os.environ["CLOACINA_VAR_STANDING_TENANT"] = "team_a"
        self.addCleanup(os.environ.pop, "CLOACINA_VAR_STANDING_TENANT", None)
        polled = graph.standing_polled()
        self.assertRegex(polled["id"], workload.EVENT_ID)
        self.assertTrue(polled["id"].startswith("rx.team_a.p."))
        event = {"id": "rx.team_a.k.1795773600.0", "kind": "k"}
        line = graph.mark_line(standing_events=event, standing_polled=polled)
        # As the agent logs the worker's line: a prefix, and its pid after.
        mark = reactors.parse_mark(f"INFO worker_output: {line} pid=12")
        self.assertEqual(mark["ids"], sorted([event["id"], polled["id"]]))
        self.assertEqual(mark["sources"][workload.REACTOR_EVENTS], event["id"])
        # The first firing may have one source only.
        self.assertEqual(reactors.parse_mark(graph.mark_line(standing_events=None,
                                                             standing_polled=polled))["ids"],
                         [polled["id"]])
        with open(os.devnull, "w", encoding="utf-8") as quiet:
            saved, sys.stdout = sys.stdout, quiet
            try:
                out = record(event, None)
            finally:
                sys.stdout = saved
        self.assertEqual(out, {"ids": [event["id"]]})


# --- reading -----------------------------------------------------------------------


class ReadingTest(unittest.TestCase):
    def test_a_mark_in_text_with_colours_and_in_json(self):
        body = '{"ids": ["rx.team_a.k.1.0"], "reactor": "standing_reactor_rx"}'
        coloured = f"\x1b[32m INFO\x1b[0m worker_output: STANDING_REACTOR_MARK {body} \x1b[3mpid\x1b[0m=4"
        self.assertEqual(reactors.parse_mark(coloured)["ids"], ["rx.team_a.k.1.0"])
        as_json = json.dumps({"level": "INFO", "target": "worker_output",
                              "fields": {"message": f"STANDING_REACTOR_MARK {body}", "pid": 4}})
        self.assertEqual(reactors.parse_mark(as_json)["ids"], ["rx.team_a.k.1.0"])
        self.assertIsNone(reactors.parse_mark("STANDING_REACTOR_MARK not json"))
        self.assertIsNone(reactors.parse_mark("STANDING_MARK {}"))

    def test_the_fields_of_a_refusal_in_text_and_in_json(self):
        text = ("\x1b[32m INFO\x1b[0m cloacina_server::routes::delivery_ws: " + reactors.REFUSED
                + ' \x1b[3magent_id\x1b[0m\x1b[2m=\x1b[0m"pod-1" \x1b[3mreactor\x1b[0m\x1b[2m=\x1b[0m'
                  "standing_reactor_rx \x1b[3mepoch\x1b[0m\x1b[2m=\x1b[0m3")
        self.assertEqual(reactors.refusals([{"at": "2026-11-27T11:00:00Z", "text": text}]),
                         [{"at": 1795777200.0, "agent": "pod-1", "epoch": 3}])
        as_json = json.dumps({"fields": {"message": reactors.REFUSED, "agent_id": "pod-2",
                                         "reactor": "standing_reactor_rx", "epoch": 4}})
        self.assertEqual(reactors.refusals([{"at": None, "text": as_json}])[0]["epoch"], 4)
        other = json.dumps({"fields": {"message": reactors.REFUSED, "agent_id": "pod-2",
                                       "reactor": "another_rx", "epoch": 4}})
        self.assertEqual(reactors.refusals([{"at": None, "text": other}]), [])

    def test_the_ids_of_a_stored_firing(self):
        rows = [{"payload": "\\002\\000standing_events\\053{\"id\":\"rx.team_b.k.17.0\"}"
                            "standing_polled{\"id\":\"rx.team_b.p.16.0\"}"},
                {"payload": "standing_events{\"id\":\"rx.team_b.k.17.0\"}"}, {"payload": None}]
        self.assertEqual(reactors.stored_ids(rows), {"rx.team_b.k.17.0": 2, "rx.team_b.p.16.0": 1})

    def test_the_events_a_driver_sent(self):
        snapshot = engine.Snapshot(healthy())
        events = reactors.sent_events(snapshot, "team_a")
        self.assertEqual(len(events), 10)
        produced = [e for e in events if e["kind"] == "produced"]
        self.assertEqual((produced[0]["id"], produced[0]["partition"], produced[0]["offset"]),
                         ("rx.team_a.k.1795773600.0", 0, 40))

    def test_a_refused_produce_or_inject_is_no_event(self):
        data = healthy()
        row = tenant(data, "team_c")["db"]["driver_runs"]["rows"][-1]
        actions = row["context"]["standing_driver_actions"]
        actions[0]["status"] = 503
        actions[1]["events"][0]["status"] = 404
        events = reactors.sent_events(engine.Snapshot(data), "team_c")
        self.assertEqual([e["id"] for e in events], ["rx.team_c.i.1795773600.1"])


# --- the rules ---------------------------------------------------------------------


class RulesTest(unittest.TestCase):
    def test_each_rule_holds_on_the_recorded_snapshot(self):
        verdicts = judge(healthy())
        for rule_id in RULES:
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS,
                             f"{rule_id}: {verdicts[rule_id].evidence}")
        self.assertIn("20 events (12 produced, 8 injected)", verdicts["reactors.every_event"].evidence)
        self.assertIn("2 window(s)", verdicts["reactors.no_lost_firing"].evidence)
        self.assertIn("12 produced events", verdicts["reactors.committed_offset"].evidence)
        self.assertIn("1 checkpoints of a stale epoch", verdicts["reactors.stale_epoch"].evidence)

    def test_an_event_in_no_firing_breaks_the_every_event_rule(self):
        data = healthy()
        drop_firing(data, "team_b", "rx.team_b.i.1795773600.1")
        verdict = judge(data)["reactors.every_event"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_b injected rx.team_b.i.1795773600.1", verdict.details[0])

    def test_a_mark_alone_is_enough(self):
        data = healthy()
        self.assertNotIn("rx.team_c.i.1795773600.0",
                         json.dumps(tenant(data, "team_c")["db"]["reactor_firings"]))
        self.assertEqual(judge(data)["reactors.every_event"].state, engine.HOLDS)
        drop_mark(data, "team_c", "rx.team_c.i.1795773600.0")
        self.assertEqual(judge(data)["reactors.every_event"].state, engine.BROKEN)

    def test_with_the_marks_away_the_stored_firings_judge(self):
        data = healthy()
        tenant(data, "team_b")["logs"]["reactor_marks"] = {"error": "kubectl logs: no route"}
        verdict = judge(data)["reactors.every_event"]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)
        self.assertIn("the marks are not read", verdict.evidence)

    def test_an_event_too_young_is_not_judged(self):
        data = healthy()
        for name in workload.TENANTS:
            tenant(data, name)["db"]["reactor_firings"]["rows"] = []
            tenant(data, name)["logs"]["reactor_marks"]["rows"] = []
        data["admin"]["db"]["clock"]["rows"][0]["now"] = "2026-11-27T10:05:00+00:00"
        self.assertEqual(judge(data)["reactors.every_event"].state, engine.UNKNOWN)

    def test_no_driver_run_is_cannot_judge(self):
        data = healthy()
        for name in workload.TENANTS:
            tenant(data, name)["db"]["driver_runs"]["rows"] = []
        verdicts = judge(data)
        self.assertEqual(verdicts["reactors.every_event"].state, engine.UNKNOWN)
        self.assertEqual(verdicts["reactors.committed_offset"].state, engine.UNKNOWN)

    def test_a_lost_event_next_to_a_kill_breaks_the_lost_firing_rule(self):
        data = healthy()
        drop_mark(data, "team_a", "rx.team_a.i.1795777200.1")
        verdict = judge(data)["reactors.no_lost_firing"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("kill_agent of team_a pod cloacina-agent-7f6b9-q8r2s", verdict.details[0])
        self.assertIn("rx.team_a.i.1795777200.1", verdict.details[0])

    def test_a_kill_judges_the_events_of_its_own_tenant_only(self):
        data = healthy()
        # A team_b event at 11:00 with no firing: no window of team_b is near.
        row = tenant(data, "team_b")["db"]["driver_runs"]["rows"][-1]
        row["context"]["standing_driver_actions"][1]["events"][0]["sent_at"] = "2026-11-27T11:00:30Z"
        drop_firing(data, "team_b", "rx.team_b.i.1795773600.0")
        verdict = judge(data)["reactors.no_lost_firing"]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.evidence)

    def test_a_window_still_settling_is_not_judged(self):
        data = healthy()
        data["admin"]["db"]["clock"]["rows"][0]["now"] = "2026-11-27T10:10:00+00:00"
        verdict = judge(data)["reactors.no_lost_firing"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("window(s) still settling", verdict.evidence)

    def test_no_window_is_cannot_judge(self):
        data = healthy()
        data["disturbances"] = []
        self.assertEqual(judge(data)["reactors.no_lost_firing"].state, engine.UNKNOWN)

    def test_a_commit_past_a_stored_firing_breaks_the_offset_rule(self):
        data = healthy()
        # A commit with no stored checkpoint of the firing behind it.
        drop_firing(data, "team_a", "rx.team_a.k.1795777200.2")
        verdicts = judge(data)
        verdict = verdicts["reactors.committed_offset"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("rx.team_a.k.1795777200.2", verdict.details[0])
        self.assertIn("committed offset 44", verdict.details[0])

    def test_an_event_at_or_past_the_committed_offset_is_not_judged(self):
        data = healthy()
        data["kafka"]["team_a"]["partitions"][0]["committed"] = 43
        drop_firing(data, "team_a", "rx.team_a.k.1795777200.2")
        drop_mark(data, "team_a", "rx.team_a.k.1795777200.2")
        self.assertEqual(judge(data)["reactors.committed_offset"].state, engine.HOLDS)

    def test_no_commit_and_no_group_are_cannot_judge(self):
        data = healthy()
        for name in workload.TENANTS:
            for row in data["kafka"][name]["partitions"]:
                row["committed"] = None
        self.assertEqual(judge(data)["reactors.committed_offset"].state, engine.UNKNOWN)
        data = healthy()
        data["kafka"]["team_b"] = {"error": "kubectl exec: pod not found"}
        verdict = judge(data)["reactors.committed_offset"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("could not be read", verdict.evidence)
        del data["kafka"]
        self.assertEqual(judge(data)["reactors.committed_offset"].state, engine.UNKNOWN)

    def test_no_refusal_is_cannot_judge(self):
        data = healthy()
        data["admin"]["logs"]["reactor_refusals"]["rows"] = []
        verdict = judge(data)["reactors.stale_epoch"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("1 time(s)", verdict.evidence)

    def test_a_stored_checkpoint_of_an_old_epoch_long_after_the_move_breaks(self):
        data = healthy()
        tenant(data, "team_a")["db"]["reactor_checkpoint"]["rows"][0]["epoch"] = 1
        verdict = judge(data)["reactors.stale_epoch"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_a: the stored checkpoint is of epoch 1", verdict.details[0])

    def test_an_old_epoch_just_after_the_move_is_not_a_fault(self):
        data = healthy()
        tenant(data, "team_a")["db"]["reactor_checkpoint"]["rows"][0]["epoch"] = 1
        data["admin"]["db"]["reactor_assignments"]["rows"][0]["assigned_at"] = "2026-11-27T12:18:00"
        self.assertEqual(judge(data)["reactors.stale_epoch"].state, engine.HOLDS)

    def test_a_stored_checkpoint_above_the_epoch_breaks(self):
        data = healthy()
        tenant(data, "team_b")["db"]["reactor_checkpoint"]["rows"][0]["epoch"] = 2
        self.assertEqual(judge(data)["reactors.stale_epoch"].state, engine.BROKEN)

    def test_a_refusal_of_the_owner_at_its_epoch_breaks(self):
        data = healthy()
        data["admin"]["logs"]["reactor_refusals"]["rows"].append(
            {"pod": "bdd-standing-cloacina-server-5f7c9-b", "at": "2026-11-27T12:00:00.000Z",
             "text": f"INFO cloacina_server::routes::delivery_ws: {reactors.REFUSED} "
                     'agent_id="cloacina-agent-5c8e1-b1" reactor=standing_reactor_rx epoch=1'})
        verdict = judge(data)["reactors.stale_epoch"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_b: the checkpoint of the owner cloacina-agent-5c8e1-b1", verdict.details[0])

    def test_a_refusal_of_an_agent_of_no_known_tenant_counts_as_stale(self):
        data = healthy()
        data["disturbances"] = [d for d in data["disturbances"] if d["kind"] != "kill_agent"]
        data["admin"]["logs"]["reactor_refusals"]["rows"][0]["text"] = (
            data["admin"]["logs"]["reactor_refusals"]["rows"][0]["text"].replace(
                "cloacina-agent-7f6b9-q8r2s", "cloacina-agent-gone-1"))
        verdict = judge(data)["reactors.stale_epoch"]
        self.assertEqual(verdict.state, engine.HOLDS)
        self.assertIn("tenant not known", " ".join(verdict.details))


# --- the broker ---------------------------------------------------------------------


RPK_DESCRIBE = """GROUP        standing-reactor-team_a
COORDINATOR  0
STATE        Stable
BALANCER     range
MEMBERS      1
TOTAL-LAG    0

TOPIC                    PARTITION  CURRENT-OFFSET  LOG-START-OFFSET  LOG-END-OFFSET  LAG  MEMBER-ID   CLIENT-ID  HOST
standing.reactor.team_a  0          44              0                 44              0    rdkafka-1   rdkafka    10.42.0.7
standing.reactor.team_a  1          -               0                 3               -
"""


class BrokerTest(unittest.TestCase):
    def test_the_group_table_of_rpk(self):
        self.assertEqual(redpanda.parse_group(RPK_DESCRIBE), [
            {"topic": "standing.reactor.team_a", "partition": 0, "committed": 44, "log_end": 44},
            {"topic": "standing.reactor.team_a", "partition": 1, "committed": None, "log_end": 3}])
        self.assertEqual(redpanda.parse_group("GROUP x\nSTATE Dead\n"), [])
        self.assertEqual(redpanda.parse_group(""), [])

    def test_the_manifests_of_the_broker(self):
        deployment, service = redpanda.manifests("cloacina-bdd-standing")
        self.assertEqual(deployment["metadata"]["name"], workload.REDPANDA)
        container = deployment["spec"]["template"]["spec"]["containers"][0]
        args = " ".join(container["args"])
        self.assertIn("--mode dev-container --smp 1 --memory 512M", args)
        self.assertIn("internal://standing-redpanda.cloacina-bdd-standing.svc.cluster.local:9092", args)
        self.assertEqual(container["resources"]["limits"]["memory"], "1Gi")
        self.assertEqual(container["readinessProbe"]["httpGet"]["port"], workload.REDPANDA_ADMIN_PORT)
        self.assertEqual(sorted(p["port"] for p in service["spec"]["ports"]), [8082, 9092, 9644])
        self.assertEqual(service["spec"]["selector"], deployment["spec"]["selector"]["matchLabels"])

    def test_the_commands_in_the_broker_pod(self):
        made = redpanda.create_topic_args("ns", "team_b")
        self.assertEqual(made[:4], ["exec", "-n", "ns", "deploy/standing-redpanda"])
        self.assertIn("standing.reactor.team_b", made)
        self.assertEqual(made[made.index("-p") + 1], str(workload.REACTOR_PARTITIONS))
        self.assertIn("standing-reactor-team_b", redpanda.describe_group_args("ns", "team_b"))
        self.assertTrue(redpanda.topic_made(0, "TOPIC  STATUS\nx  OK"))
        self.assertTrue(redpanda.topic_made(1, "x  TOPIC_ALREADY_EXISTS: The topic has already been created"))
        self.assertFalse(redpanda.topic_made(1, "unable to dial"))

    def test_the_agents_of_a_tenant_reach_the_broker_and_get_its_address(self):
        policy = redpanda.agent_egress_policy("team_c", "cloacina-bdd-standing")
        self.assertEqual(policy["metadata"]["namespace"], "cloacina-tenant-team-c")
        rule = policy["spec"]["egress"][0]
        self.assertEqual(rule["to"][0]["podSelector"]["matchLabels"], redpanda.LABELS)
        self.assertEqual(sorted(p["port"] for p in rule["ports"]), [8082, 9092])
        secret = redpanda.tenant_env_secret("team_c", "cloacina-bdd-standing")
        self.assertEqual(secret["metadata"]["name"], "cloacina-tenant-env")
        self.assertEqual(secret["stringData"]["CLOACINA_VAR_STANDING_REACTOR_TOPIC"], "standing.reactor.team_c")
        self.assertEqual(secret["stringData"]["CLOACINA_VAR_STANDING_TENANT"], "team_c")

    def test_the_group_is_read_before_the_database(self):
        order = []

        class Kafka:
            def read_group(self, name):
                order.append(f"kafka {name}")
                return {"group": workload.reactor_group(name), "partitions": []}

        class Database:
            def query(self, sql):
                order.append("db")
                return {"rows": []}

        class Api:
            def get(self, path, key):
                return {"status": 200, "body": {}}

        registry = rules.load()
        data = sources.collect(registry, Api(), Database(), {"team_a": "k"}, kafka=Kafka())
        self.assertEqual(order[0], "kafka team_a")
        self.assertIn("db", order)
        self.assertEqual(data["kafka"]["team_a"]["group"], "standing-reactor-team_a")
        self.assertEqual(engine.Snapshot(data).kafka("team_a")["partitions"], [])

    def test_a_tenant_name_that_is_not_a_schema_is_not_read(self):
        reader = sources.Kafka(None, "ns", kubectl="/nonexistent/kubectl")
        self.assertIn("not a tenant name", reader.read_group("team_a; rm")["error"])
        self.assertIn("error", reader.read_group("team_a"))


# --- the kill of a reactor's owner ----------------------------------------------------


class ReactorApi(FakeApi):
    def __init__(self, owner, epoch=3, **kwargs):
        super().__init__(**kwargs)
        self.owner, self.epoch = owner, epoch

    def call(self, method, path, key=None, body=None):
        if path == "/v1/health/reactors":
            self.calls.append((method, path, key, body))
            return 200, {"items": [{"name": workload.REACTOR, "owner_agent_id": self.owner,
                                    "epoch": self.epoch}]}
        return super().call(method, path, key, body)


class OwnerKillTest(unittest.TestCase):
    def test_every_second_turn_of_the_tenants_kills_owners(self):
        self.assertEqual(disturb.schedule_problems(), [])
        kills = [item for item in disturb.plan(0, 86400 - 1) if item.kind == "kill_agent"]
        self.assertEqual(len(kills), 6)
        for name in workload.TENANTS:
            mine = [item.owner for item in kills if item.tenant == name]
            self.assertEqual(sorted(mine), [False, True], name)
        owner = next(item for item in kills if item.owner)
        self.assertIn("of the owner of", owner.describe())
        steps = " ".join(disturb.commands_of(owner))
        self.assertIn("GET /v1/health/reactors", steps)
        self.assertIn(workload.REACTOR, steps)

    def test_the_owner_pod_is_killed_and_the_window_names_the_reactor(self):
        namespace = disturb.tenant_namespace("team_b")
        with tempfile.TemporaryDirectory() as folder:
            kubectl = FakeKubectl(agent_pods={namespace: ("cloacina-agent-x1", "cloacina-agent-x2")})
            setup = Setup(folder, kubectl=kubectl, api=ReactorApi("cloacina-agent-x2"))
            closed = setup.runner.run_now("kill_agent", tenant="team_b", mode="force", owner=True)
            self.assertEqual(closed["pod"], "cloacina-agent-x2")
            self.assertEqual((closed["reactor"], closed["epoch"]), (workload.REACTOR, 3))
            self.assertNotIn("in_flight", closed)
            self.assertIn("the owner of", closed["chosen"])
            deletes = kubectl.commands("delete")
            self.assertEqual(deletes[0][:3], ["delete", "pod", "cloacina-agent-x2"])
            self.assertIn(("GET", "/v1/health/reactors", "read-team_b", None), setup.runner.api.calls)

    def test_an_owner_that_is_no_running_pod_is_no_disturbance(self):
        namespace = disturb.tenant_namespace("team_b")
        with tempfile.TemporaryDirectory() as folder:
            kubectl = FakeKubectl(agent_pods={namespace: ("cloacina-agent-x1",)})
            setup = Setup(folder, kubectl=kubectl, api=ReactorApi("cloacina-agent-gone"))
            self.assertIsNone(setup.runner.run_now("kill_agent", tenant="team_b", owner=True))
            self.assertEqual(kubectl.commands("delete"), [])
            self.assertFalse(os.path.exists(setup.record_path))
            skipped = [line for line in setup.lines(setup.log_path) if line["event"] == "skipped"]
            self.assertIn("is not a running pod", skipped[-1]["reason"])

    def test_owner_is_for_a_kill_with_no_pod_named(self):
        with tempfile.TemporaryDirectory() as folder:
            setup = Setup(folder)
            with self.assertRaises(disturb.Refused):
                setup.runner.run_now("restart_server", owner=True)
            with self.assertRaises(disturb.Refused):
                setup.runner.run_now("kill_agent", tenant="team_a", pod="p", owner=True)


if __name__ == "__main__":
    unittest.main()
