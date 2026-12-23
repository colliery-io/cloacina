"""The chapter "Providers, AWS" (CLOACINA-T-1396): its rules on the recorded
snapshot and on changed copies of it, the fixture of the AWS workflow, and
the pod of the AWS Emulator with its relay. Nothing here reaches a server, a
cluster or an emulator: the relay is run on localhost against a stand-in."""

from __future__ import annotations

import http.client
import importlib.util
import json
import os
import re
import socket
import sys
import threading
import time
import unittest

from suite import aws_emulator, disturb, engine, provider_services, rules, sources, workload
from suite.rules import _provider_runs, _shared, providers_aws
from suite.tests.test_providers import (Context, fake_cloaca, kill_window, quiet, stops,
                                        without_stops)

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
ROOT = HERE
for _ in range(5):
    ROOT = os.path.dirname(ROOT)
FIXTURE = os.path.join(ROOT, "examples", "fixtures", workload.AWS_PACKAGE)
NAMESPACE = disturb.NAMESPACE

RULES = ("providers_aws.run_once", "providers_aws.written_once", "providers_aws.read_back",
         "providers_aws.service_away", "providers_aws.service_back")
RUN_ONCE, WRITTEN, READ_BACK, AWAY, BACK = RULES
# Fire times of the recorded snapshot: the AWS Emulator was stopped from
# 10:18:00 to 10:23:45. The run of team_a at 10:20 failed at `s3_put` after
# three attempts; its run at 10:25 found a new emulator and completed.
STOPPED, AFTER = "10:20", "10:25"


def healthy():
    return sources.read_snapshot(HEALTHY)


def judge(data):
    registry = rules.load()
    snapshot = engine.Snapshot(data)
    return {rule.id: rule.judge(snapshot) for rule in registry.rules if rule.id in RULES}


def run_id(tenant, hhmm):
    return workload.aws_run_id(tenant, engine.parse_time(f"2026-11-27T{hhmm}:00Z"))


def task_rows(data, tenant, hhmm, task=None):
    """The rows of one run of the recorded snapshot, or the row of one task."""
    rows = [row for row in data["tenants"][tenant]["db"]["aws_tasks"]["rows"]
            if row["provider_run"] == run_id(tenant, hhmm)]
    if task is None:
        return rows
    return next(row for row in rows if row["task_name"].endswith(f"::{task}"))


def set_result(data, tenant, hhmm, **values):
    for row in task_rows(data, tenant, hhmm):
        row["result"] = dict(row["result"], **values)


def at_window_start(data, stamp, guard=False):
    """Move the clock so that the query window of the AWS rows starts at
    `stamp` (with `guard`: so that the guard ends at `stamp`), and drop the
    rows that the query no longer has."""
    start = engine.parse_time(stamp)
    if guard:
        start -= _shared.NEIGHBOUR_GUARD_SECONDS
    data["admin"]["db"]["clock"]["rows"] = [{"now": start + _provider_runs.WINDOW_SECONDS}]
    for tenant in workload.TENANTS:
        rows = data["tenants"][tenant]["db"]["aws_tasks"]["rows"]
        rows[:] = [row for row in rows if engine.parse_time(row["run_started_at"]) > start]


# --- the fixture -----------------------------------------------------------------


def load_tasks(environment=None):
    """The fixture's module with a stand-in for `cloaca`, and what it
    declared in order. `environment` replaces the variables the module reads
    when it is imported."""
    made = []
    path = os.path.join(FIXTURE, "workflow", workload.AWS_WORKFLOW, "tasks.py")
    names = ("CLOACINA_VAR_STANDING_TENANT", "AWS_ENDPOINT_URL")
    saved_env = {name: os.environ.get(name) for name in names}
    for name in names:
        os.environ.pop(name, None)
    os.environ.update(environment or {})
    saved = sys.modules.get("cloaca")
    sys.modules["cloaca"] = fake_cloaca(made)
    no_bytecode, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec = importlib.util.spec_from_file_location("fixture_standing_aws", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = no_bytecode
        if saved is None:
            del sys.modules["cloaca"]
        else:
            sys.modules["cloaca"] = saved
        for name, value in saved_env.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value
    return module, made


def agent_environment(tenant="team_a"):
    """What an agent of the tenant has from `cloacina-tenant-env`."""
    env = dict(workload.tenant_env(tenant, NAMESPACE))
    env.update(provider_services.tenant_env(tenant, NAMESPACE, provider_services.new_credentials()))
    return env


class FixtureTest(unittest.TestCase):
    def setUp(self):
        self.module, self.made = load_tasks(agent_environment())
        self.nodes = [item for item in self.made if "trigger" not in item]
        self.members = {item["id"]: item for item in self.nodes if "from_" in item}

    def test_the_fixture_and_the_description_agree(self):
        self.assertEqual(self.module.WORKFLOW, workload.AWS_WORKFLOW)
        self.assertEqual(self.module.RESULT_KEY, workload.AWS_RESULT_KEY)
        self.assertEqual(self.module.RUN_KEY, workload.AWS_RUN_KEY)
        self.assertEqual(self.module.MARKS_TABLE, workload.AWS_MARKS_TABLE)
        self.assertEqual(self.module.LAKE_TABLE, workload.AWS_LAKE_TABLE)
        self.assertEqual(self.module.LAKE_MAX_SNAPSHOTS, workload.AWS_LAKE_MAX_SNAPSHOTS)
        # The members, in order, each from its provider.
        found = tuple((item["id"], item["from_"].split("@")[0].replace("cloacina-provider-", ""))
                      for item in self.nodes if "from_" in item)
        self.assertEqual(found, workload.AWS_TASKS)
        for item in self.members.values():
            self.assertEqual(item["runtime"], "native", item["id"])
        # One chain: each node depends on the node before it.
        ids = [item["id"] for item in self.nodes]
        self.assertEqual(ids[0], "prepare")
        self.assertEqual(ids[-1], "done")
        for before, item in zip(ids, self.nodes[1:]):
            self.assertEqual(item["dependencies"], [before], item["id"])
        triggers = [item["trigger"] for item in self.made if "trigger" in item]
        self.assertEqual(triggers, [{"on": workload.AWS_WORKFLOW, "cron": workload.FIVE_MINUTES}])
        schedule = next(s for s in workload.SCHEDULES if s.workflow == workload.AWS_WORKFLOW)
        self.assertEqual(schedule.cron, workload.FIVE_MINUTES)
        self.assertEqual(self.module.run_id("team_a", "2026-11-27T12:15:00+00:00")[0],
                         workload.aws_run_id("team_a", 1795781700))

    def test_the_package_bundles_the_four_providers(self):
        with open(os.path.join(FIXTURE, "package.toml"), encoding="utf-8") as handle:
            text = handle.read()
        self.assertIn(f'name = "{workload.AWS_PACKAGE}"', text)
        self.assertIn(f'workflow_name = "{workload.AWS_WORKFLOW}"', text)
        for provider in sorted({provider for _task, provider in workload.AWS_TASKS}):
            self.assertIn(f'cloacina-provider-{provider} = {{ path = "__WORKSPACE__/providers/'
                          f'cloacina-provider-{provider}" }}', text)
            self.assertTrue(os.path.isdir(os.path.join(ROOT, "providers",
                                                       f"cloacina-provider-{provider}")))
        package = next(p for p in workload.PACKAGES if p.name == workload.AWS_PACKAGE)
        self.assertEqual((package.workflow, package.language), (workload.AWS_WORKFLOW, "python"))

    def test_each_member_names_the_version_of_its_provider(self):
        for item in self.nodes:
            if "from_" not in item:
                continue
            name, pin = item["from_"].split("@")
            with open(os.path.join(ROOT, "providers", name, "Cargo.toml"), encoding="utf-8") as handle:
                version = re.search(r'^version = "([^"]+)"', handle.read(), re.M).group(1)
            self.assertEqual(pin, version, name)

    def test_the_members_use_the_bucket_the_database_and_the_endpoint_of_the_tenant(self):
        bucket, database = aws_emulator.bucket("team_a"), aws_emulator.database("team_a")
        self.assertEqual((self.module.BUCKET, self.module.DATABASE), (bucket, database))
        for name, item in self.members.items():
            config = item["config"]
            # A set endpoint gives path style for S3, which the emulator needs.
            self.assertEqual(config["endpoint"], aws_emulator.endpoint(NAMESPACE), name)
            self.assertEqual(config["region"], "", name)
            if "bucket" in config:
                self.assertEqual(config["bucket"], bucket, name)
            if "database" in config:
                self.assertEqual(config["database"], database, name)
            if "output_location" in config:
                self.assertTrue(config["output_location"].startswith(f"s3://{bucket}/scratch/athena/"),
                                name)
        self.assertEqual(self.members["glue_table"]["config"]["location"],
                         f"s3://{bucket}/scratch/marks/")
        self.assertEqual(json.loads(self.members["glue_table"]["config"]["columns"]),
                         [{"name": "run", "type": "string"}, {"name": "slot", "type": "bigint"}])
        self.assertIn("'table_type' = 'ICEBERG'", self.members["lake_table"]["config"]["query"])
        self.assertIn("IF NOT EXISTS", self.members["lake_table"]["config"]["query"])
        # Each Athena task has its own result folder.
        folders = [item["config"]["output_location"] for item in self.members.values()
                   if "output_location" in item["config"]]
        self.assertEqual(len(folders), len(set(folders)))

    def test_another_tenant_gets_its_own_names(self):
        module, _made = load_tasks(agent_environment("team_b"))
        self.assertEqual((module.BUCKET, module.DATABASE),
                         ("standing-team-b", "standing_team_b"))

    def test_the_python_tasks_carry_the_run_through_the_chain(self):
        fn = {item["id"]: item["fn"] for item in self.nodes if "fn" in item}
        context = Context({"scheduled_time": "2026-11-27T12:15:00+00:00"})
        run = workload.aws_run_id("team_a", 1795781700)
        quiet(fn["prepare"], context)
        self.assertEqual(context.get(workload.AWS_RUN_KEY), run)
        self.assertEqual(context.get("object_key"), f"{run}.csv")
        self.assertEqual(context.get("body"), f"{run},1795781700\n")
        self.assertEqual(context.get("list_prefix"), run)
        # What s3 `list` and glue `create_table` give back.
        context.values.update(keys=[f"{run}.csv"], key_count=1, size=33, table="marks",
                              location="s3://standing-team-a/scratch/marks/", format="csv",
                              columns=[{"name": "run", "type": "string"},
                                       {"name": "slot", "type": "bigint"}], version_id="0")
        quiet(fn["keep"], context)
        self.assertEqual(context.get("query_text"),
                         f"SELECT run, slot FROM marks WHERE run = '{run}'")
        self.assertEqual(context.get("body"), "")
        # What athena `run_query`, s3 `get_object` and iceberg `list_snapshots` give back.
        result_key = "scratch/athena/select/q1.csv"
        context.values.update(state="SUCCEEDED", object_key=result_key,
                              body=f'"run","slot"\n"{run}","1795781700"\n',
                              snapshots=[{"snapshot_id": 1}], snapshot_count=1)
        quiet(fn["mark"], context)
        self.assertEqual(context.get("query_text"), f"INSERT INTO lake VALUES ('{run}', 1795781700)")
        self.assertEqual(context.get("snapshots"), [])
        context.values.update(
            snapshots=[{"snapshot_id": 1, "operation": "append", "summary": {"added-records": "1"}},
                       {"snapshot_id": 2, "operation": "append", "summary": {"added-records": "1"}}],
            snapshot_count=2)
        quiet(fn["collect"], context)
        self.assertEqual(context.get("query_text"), "SELECT 1")
        self.assertEqual(context.get("list_prefix"), "")
        context.values.update(keys=["marks/" + f"{run}.csv", "athena/select/q1.csv",
                                    "athena/select/q1.csv.metadata", "athena/append/q2.csv",
                                    "athena/select/other.csv"])
        quiet(fn["sweep"], context)
        self.assertEqual(context.get("object_keys"),
                         ["athena/append/q2.csv", "athena/select/q1.csv",
                          "athena/select/q1.csv.metadata", f"marks/{run}.csv"])
        context.values.update(deleted_count=4, deleted=context.get("object_keys"))
        quiet(fn["done"], context)
        self.assertEqual(context.get(workload.AWS_RESULT_KEY), {
            "run": run, "bucket": "standing-team-a", "database": "standing_team_a",
            "s3_keys": [f"{run}.csv"], "s3_size": 33, "glue_table": "marks",
            "glue_location": "s3://standing-team-a/scratch/marks/", "glue_format": "csv",
            "glue_columns": ["run", "slot"], "glue_version": "0",
            "athena_state": "SUCCEEDED", "athena_result": result_key,
            "athena_rows": [[run, "1795781700"]], "lake_before": 1, "lake_after": 2,
            "lake_operation": "append", "lake_added_records": "1", "deleted": 4})

    def test_a_full_iceberg_table_is_dropped(self):
        fn = {item["id"]: item["fn"] for item in self.nodes if "fn" in item}
        context = Context({"snapshot_count": workload.AWS_LAKE_MAX_SNAPSHOTS, "snapshots": []})
        quiet(fn["collect"], context)
        self.assertEqual(context.get("query_text"), "DROP TABLE IF EXISTS lake")

    def test_the_sweep_takes_old_objects_and_leaves_the_objects_of_other_runs(self):
        run = workload.aws_run_id("team_a", 1795781700)
        young = "marks/" + workload.aws_run_id("team_a", 1795781400) + ".csv"
        old = "marks/" + workload.aws_run_id("team_a", 1795781700 - 3900) + ".csv"
        keys = self.module.swept([young, old, "marks/aw.team_a.m5.csv", "athena/select/x.csv",
                                  "athena/table/t.txt", "athena/trim/u.csv"], run, "")
        self.assertEqual(keys, ["athena/table/t.txt", "athena/trim/u.csv", old, f"marks/{run}.csv"])

    def test_a_run_by_hand_has_its_own_id(self):
        run, slot = self.module.run_id("team_a", None, now=12.5)
        self.assertEqual((run, slot), ("aw.team_a.m12500", 12500))
        self.assertIsNone(self.module.fire_time(run))


# --- the emulator's pod ----------------------------------------------------------


class EmulatorTest(unittest.TestCase):
    def test_a_tenant_has_its_own_bucket_database_and_key_pair(self):
        self.assertEqual(aws_emulator.bucket("team_a"), "standing-team-a")
        self.assertEqual(aws_emulator.database("team_a"), "standing_team_a")
        with self.assertRaises(ValueError):
            aws_emulator.bucket("Team-A")
        first = provider_services.new_credentials()
        second = provider_services.new_credentials()
        env_a = provider_services.tenant_env("team_a", NAMESPACE, first)
        env_b = provider_services.tenant_env("team_b", NAMESPACE, second)
        self.assertIn("AWS_SECRET_ACCESS_KEY", provider_services.CREDENTIALS)
        self.assertRegex(env_a["AWS_SECRET_ACCESS_KEY"], r"^[0-9a-f]{32}$")
        self.assertNotEqual(env_a["AWS_SECRET_ACCESS_KEY"], env_b["AWS_SECRET_ACCESS_KEY"])
        self.assertNotEqual(env_a["AWS_ACCESS_KEY_ID"], env_b["AWS_ACCESS_KEY_ID"])
        self.assertEqual(env_a["AWS_ENDPOINT_URL"],
                         f"http://standing-aws-emulator.{NAMESPACE}.svc.cluster.local:9298")
        self.assertEqual(env_a["AWS_REGION"], "us-east-1")
        self.assertEqual(env_a["AWS_EC2_METADATA_DISABLED"], "true")
        # A later bring-up keeps the key.
        self.assertEqual(provider_services.new_credentials(env_a)["AWS_SECRET_ACCESS_KEY"],
                         env_a["AWS_SECRET_ACCESS_KEY"])

    def test_the_pod_has_the_emulator_and_the_relay_on_one_shared_folder(self):
        made = aws_emulator.manifests(NAMESPACE, "registry:5000/cloacina-aws-emulator:1",
                                      "registry:5000/cloacina-agent:x", "script", ("team_b", "team_a"))
        kinds = [item["kind"] for item in made]
        self.assertEqual(kinds, ["ConfigMap", "Deployment", "Service"])
        pod = made[1]["spec"]["template"]["spec"]
        emulator, relay = pod["containers"]
        self.assertEqual(made[1]["spec"]["strategy"], {"type": "Recreate"})
        self.assertEqual(emulator["args"], ["--bind", "127.0.0.1", "--port", "9297",
                                            "--auth", "off", "--telemetry", "off"])
        self.assertNotIn("ports", emulator)
        self.assertEqual(relay["command"][-2:], ["--buckets", "standing-team-a,standing-team-b"])
        self.assertEqual(relay["readinessProbe"]["httpGet"]["port"], aws_emulator.HEALTH_PORT)
        # Both containers see the folder where the emulator writes `ca.pem`,
        # and run as the same user: the file has mode 0600.
        for container in (emulator, relay):
            self.assertIn(aws_emulator.HOME, [m["mountPath"] for m in container["volumeMounts"]])
        self.assertEqual(pod["securityContext"]["runAsUser"], aws_emulator.UID)
        self.assertTrue(aws_emulator.CA_FILE.startswith(aws_emulator.HOME + "/"))
        # The Service has the relay's port only.
        self.assertEqual([p["port"] for p in made[2]["spec"]["ports"]], [aws_emulator.PORT])
        # A changed script starts the pod again.
        other = aws_emulator.manifests(NAMESPACE, "e", "r", "script 2", ("team_a",))
        self.assertNotEqual(
            made[1]["spec"]["template"]["metadata"]["annotations"],
            other[1]["spec"]["template"]["metadata"]["annotations"])

    def test_the_image_tag_follows_the_dockerfile(self):
        with open(os.path.join(ROOT, "providers", "aws-emulator", "Dockerfile"),
                  encoding="utf-8") as handle:
            text = handle.read()
        tag = aws_emulator.image_tag(text)
        self.assertRegex(tag, r"^\d+\.\d+\.\d+-[0-9a-f]{12}$")
        self.assertEqual(tag, aws_emulator.image_tag(text))
        self.assertNotEqual(tag, aws_emulator.image_tag(text + "\n# changed\n"))
        with self.assertRaises(ValueError):
            aws_emulator.image_tag("FROM scratch\n")

    def test_the_bucket_call_names_s3_and_a_made_bucket_is_read_from_the_answer(self):
        method, path, headers = aws_emulator.bucket_request("standing-team-a", day="20261127")
        self.assertEqual((method, path), ("PUT", "/standing-team-a"))
        self.assertIn("/20261127/us-east-1/s3/aws4_request", headers["Authorization"])
        self.assertTrue(aws_emulator.bucket_made(200, b""))
        self.assertTrue(aws_emulator.bucket_made(409, b"<Code>BucketAlreadyOwnedByYou</Code>"))
        self.assertFalse(aws_emulator.bucket_made(409, b"<Code>OperationAborted</Code>"))
        self.assertFalse(aws_emulator.bucket_made(503, b""))


class StandIn:
    """A plain HTTP server on localhost in place of the emulator: it keeps
    the bucket names it was asked to make."""

    def __init__(self):
        import http.server
        made = self.made = []
        seen = self.seen = []

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_PUT(self):
                seen.append((self.path, self.headers.get("Host")))
                name = self.path.strip("/")
                status = 409 if name in made else 200
                body = b"<Code>BucketAlreadyOwnedByYou</Code>" if status == 409 else b""
                if status == 200:
                    made.append(name)
                self.send_response(status)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def plain():
    """In place of a TLS context: the stand-in speaks plain HTTP."""
    return None


class RelayTest(unittest.TestCase):
    def setUp(self):
        self.stand_in = StandIn()
        self.addCleanup(self.stand_in.close)

    def connect(self):
        return http.client.HTTPConnection("127.0.0.1", self.stand_in.port, timeout=5)

    def test_the_buckets_are_made_and_made_again_with_no_fault(self):
        names = ["standing-team-a", "standing-team-b"]
        self.assertEqual(aws_emulator.ensure_buckets(names, self.connect), [])
        self.assertEqual(self.stand_in.made, names)
        # The second time each bucket is there: still no bucket is missing.
        self.assertEqual(aws_emulator.ensure_buckets(names, self.connect), [])
        state = aws_emulator.State(names)
        self.assertFalse(state.ready())
        state.set([])
        self.assertTrue(state.ready())

    def test_an_emulator_that_is_away_leaves_each_bucket_missing(self):
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            closed = probe.getsockname()[1]

        def connect():
            return http.client.HTTPConnection("127.0.0.1", closed, timeout=2)

        self.assertEqual(aws_emulator.ensure_buckets(["standing-team-a"], connect),
                         ["standing-team-a"])

    def test_a_connection_through_the_relay_reaches_the_emulator(self):
        lines = []
        port, stop = aws_emulator.serve_relay(("127.0.0.1", 0), ("127.0.0.1", self.stand_in.port),
                                              plain, lines.append)
        self.addCleanup(stop)
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            # Two requests on one connection: the relay keeps it open.
            for name in ("standing-team-a", "standing-team-a"):
                connection.request("PUT", f"/{name}", headers={"Content-Length": "0"})
                answer = connection.getresponse()
                answer.read()
            self.assertEqual(answer.status, 409)
        finally:
            connection.close()
        self.assertEqual(self.stand_in.made, ["standing-team-a"])
        # The emulator sees the Host that the client sent.
        self.assertEqual(self.stand_in.seen[0], ("/standing-team-a", f"127.0.0.1:{port}"))
        # The relay says what went through when the connection ends.
        for _ in range(50):
            if lines:
                break
            time.sleep(0.02)
        self.assertRegex(lines[0], r"^a connection ended: \d+ bytes to the emulator, \d+ bytes back$")
        self.assertNotIn("0 bytes", lines[0])

    def test_the_relay_closes_a_client_when_the_emulator_is_away(self):
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            closed = probe.getsockname()[1]
        port, stop = aws_emulator.serve_relay(("127.0.0.1", 0), ("127.0.0.1", closed), plain)
        self.addCleanup(stop)
        with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
            client.settimeout(5)
            self.assertEqual(client.recv(1), b"")

    def test_the_health_route_says_when_each_bucket_is_there(self):
        state = aws_emulator.State(["standing-team-a"])
        server = aws_emulator.serve_health(("127.0.0.1", 0), state)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        port = server.server_address[1]

        def status():
            connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                connection.request("GET", "/health")
                answer = connection.getresponse()
                answer.read()
                return answer.status
            finally:
                connection.close()

        self.assertEqual(status(), 503)
        state.set([])
        self.assertEqual(status(), 200)


class BringUpTest(unittest.TestCase):
    def test_the_agents_of_a_tenant_reach_the_relay(self):
        policy = provider_services.agent_egress_policy("team_a", NAMESPACE)
        reached = [(rule["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
                    rule["ports"][0]["port"]) for rule in policy["spec"]["egress"]]
        self.assertIn((aws_emulator.NAME, aws_emulator.PORT), reached)
        # Not the emulator's own port.
        self.assertNotIn(aws_emulator.EMULATOR_PORT, [port for _name, port in reached])


# --- the rules -------------------------------------------------------------------


class HealthyTest(unittest.TestCase):
    def test_each_rule_holds_on_the_recorded_snapshot(self):
        verdicts = judge(healthy())
        for rule in RULES:
            self.assertEqual(verdicts[rule].state, engine.HOLDS, f"{rule}: {verdicts[rule].details}")
        self.assertIn("8 runs, each of the 13 AWS tasks once for each attempt; 7 ended completed, "
                      "1 failed while the AWS Emulator was stopped", verdicts[RUN_ONCE].evidence)
        self.assertIn("7 completed runs: one object and the table each; 7 of them counted",
                      verdicts[WRITTEN].evidence)
        self.assertIn("7 completed runs, each read back the row with its id",
                      verdicts[READ_BACK].evidence)
        self.assertIn("1 stop(s) of standing-aws-emulator: 1 runs were active in them; 1 failed at "
                      "the stopped service after the attempts of the retry policy, 0 completed",
                      verdicts[AWAY].evidence)
        self.assertIn("3 first runs after 1 stop(s) of standing-aws-emulator", verdicts[BACK].evidence)

    def test_the_recorded_rows_have_each_task_of_the_fixture(self):
        _module, made = load_tasks()
        ids = [item["id"] for item in made if "trigger" not in item]
        rows = task_rows(healthy(), "team_a", "12:15")
        self.assertEqual([row["task_name"].rsplit("::", 1)[-1] for row in rows], ids)
        self.assertEqual({row["task_name"].rsplit("::", 1)[0] for row in rows},
                         {f"team_a::{workload.AWS_PACKAGE}::{workload.AWS_WORKFLOW}"})

    def test_no_run_is_cannot_judge(self):
        data = healthy()
        for tenant in workload.TENANTS:
            data["tenants"][tenant]["db"]["aws_tasks"]["rows"] = []
        verdicts = judge(data)
        for rule in RULES:
            self.assertEqual(verdicts[rule].state, engine.UNKNOWN, rule)

    def test_a_run_that_just_ended_waits_for_the_next_pass(self):
        data = healthy()
        for row in task_rows(data, "team_a", "12:15"):
            row["run_completed_at"] = "2026-11-27T12:19:30.000"
            row["run_status"] = "Failed"
        self.assertEqual(judge(data)[RUN_ONCE].state, engine.HOLDS)


class RunOnceTest(unittest.TestCase):
    def test_a_failed_run_breaks_it_and_names_the_task(self):
        data = healthy()
        for row in task_rows(data, "team_b", "12:15"):
            row["run_status"] = "Failed"
        failed = task_rows(data, "team_b", "12:15", "athena_query")
        failed["status"] = "Failed"
        failed["error"] = "athena query q1 FAILED: TABLE_NOT_FOUND"
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        text = " ".join(verdict.details)
        self.assertIn("ended Failed, not Completed", text)
        self.assertIn("athena_query (athena) ended Failed", text)
        self.assertIn("TABLE_NOT_FOUND", text)

    def test_a_second_attempt_with_no_disturbance_breaks_it(self):
        data = healthy()
        task_rows(data, "team_a", "12:10", "s3_put")["attempt"] = 2
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("s3_put (s3) took 2 attempts with no disturbance", verdict.details[0])

    def test_a_second_attempt_beside_a_killed_agent_is_not_a_fault(self):
        data = healthy()
        task_rows(data, "team_a", "12:10", "s3_put")["attempt"] = 2
        data["disturbances"].append(kill_window("12:10"))
        self.assertEqual(judge(data)[RUN_ONCE].state, engine.HOLDS)

    def test_a_missing_task_breaks_it(self):
        data = healthy()
        rows = data["tenants"]["team_c"]["db"]["aws_tasks"]["rows"]
        rows[:] = [row for row in rows if not row["task_name"].endswith("::lake_after")]
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("no task lake_after (iceberg)", verdict.details[0])

    def test_a_run_with_no_id_in_its_context_gets_it_from_its_fire_time(self):
        data = healthy()
        for row in task_rows(data, "team_c", "12:15"):
            row["provider_run"] = None
            row["result"] = None
        run = providers_aws.runs_by_tenant(engine.Snapshot(data))["team_c"][0]
        self.assertEqual(run.run, run_id("team_c", "12:15"))
        # No run of this workflow fails on purpose.
        self.assertEqual(run.wanted(), "Completed")


class WrittenOnceTest(unittest.TestCase):
    def test_no_key_after_the_put_breaks_it(self):
        data = healthy()
        set_result(data, "team_a", "12:15", s3_keys=[])
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("s3_list found [] after s3_put", verdict.details[0])

    def test_the_bucket_of_another_tenant_breaks_it(self):
        data = healthy()
        set_result(data, "team_a", "12:15", bucket="standing-team-b")
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("not in 'standing-team-a' and 'standing_team_a'", verdict.details[0])

    def test_a_table_over_another_folder_breaks_it(self):
        data = healthy()
        set_result(data, "team_b", "12:10", glue_location="s3://standing-team-b/other/")
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("glue_table gave back", verdict.details[0])

    def test_two_snapshots_for_one_attempt_break_it(self):
        data = healthy()
        set_result(data, "team_a", "12:15", lake_after=15)
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("got 2 snapshots, the server recorded 1 attempt(s) of lake_append",
                      verdict.details[0])

    def test_no_new_snapshot_breaks_it(self):
        data = healthy()
        set_result(data, "team_a", "12:15", lake_after=13)
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("got 0 snapshots", verdict.details[0])

    def test_two_snapshots_for_two_attempts_beside_a_disturbance_hold(self):
        data = healthy()
        set_result(data, "team_a", "12:10", lake_after=14)
        task_rows(data, "team_a", "12:10", "lake_append")["attempt"] = 2
        data["disturbances"].append(kill_window("12:10"))
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        # The window is not of one tenant: the run of team_b at 12:10 is
        # beside it too.
        self.assertIn("5 of them counted", verdict.evidence)

    def test_a_run_beside_another_run_of_the_tenant_is_not_counted(self):
        data = healthy()
        # The run of 12:10 ended after the run of 12:15 started: its insert
        # is in the count of that run too.
        for row in task_rows(data, "team_a", "12:10"):
            row["run_completed_at"] = "2026-11-27T12:15:08.000"
        set_result(data, "team_a", "12:15", lake_after=15)
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("5 of them counted", verdict.evidence)

    def test_a_run_whose_neighbour_left_the_window_is_not_counted(self):
        # CLOACINA-T-1582: the run of 12:10 ran beside the run of 12:15 and
        # started 1 s before the start of the window, so the query no longer
        # has it. The run of 12:15 must not look alone.
        data = healthy()
        for row in task_rows(data, "team_a", "12:10"):
            row["run_completed_at"] = "2026-11-27T12:15:08.000"
        set_result(data, "team_a", "12:15", lake_after=15)
        at_window_start(data, "2026-11-27T12:10:02.900")
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("0 of them counted", verdict.evidence)

    def test_a_double_write_of_a_run_alone_after_the_guard_breaks_it(self):
        data = healthy()
        set_result(data, "team_a", "12:15", lake_after=15)
        # The run of 12:15 started 1 s after the guard; the runs of 12:10 are
        # in the rows as its neighbours, and none ran beside it.
        at_window_start(data, "2026-11-27T12:15:00.900", guard=True)
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("got 2 snapshots, the server recorded 1 attempt(s) of lake_append",
                      verdict.details[0])

    def test_a_snapshot_that_is_not_an_append_of_one_record_breaks_it(self):
        data = healthy()
        set_result(data, "team_c", "12:15", lake_added_records="2")
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("not an append of 1", verdict.details[0])

    def test_a_table_that_was_dropped_and_made_again_holds(self):
        data = healthy()
        # The run after a drop, or after a new start of the emulator, finds
        # no snapshot and commits the first.
        set_result(data, "team_a", "12:15", lake_before=0, lake_after=1)
        self.assertEqual(judge(data)[WRITTEN].state, engine.HOLDS)


class ReadBackTest(unittest.TestCase):
    def test_the_row_of_another_run_breaks_it(self):
        data = healthy()
        other = run_id("team_a", "12:10")
        set_result(data, "team_a", "12:15", athena_rows=[[other, "1795781400"]])
        verdict = judge(data)[READ_BACK]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("s3_get read the rows", verdict.details[0])

    def test_no_row_breaks_it(self):
        data = healthy()
        set_result(data, "team_b", "12:15", athena_rows=[])
        self.assertEqual(judge(data)[READ_BACK].state, engine.BROKEN)

    def test_two_rows_break_it(self):
        data = healthy()
        run = run_id("team_c", "12:15")
        set_result(data, "team_c", "12:15", athena_rows=[[run, "1795781700"], [run, "1795781700"]])
        self.assertEqual(judge(data)[READ_BACK].state, engine.BROKEN)

    def test_a_run_by_hand_is_read_by_its_own_number(self):
        data = healthy()
        for row in task_rows(data, "team_c", "12:15"):
            row["provider_run"] = "aw.team_c.m1795781701000"
            row["result"] = dict(row["result"], run="aw.team_c.m1795781701000",
                                 s3_keys=["aw.team_c.m1795781701000.csv"],
                                 athena_rows=[["aw.team_c.m1795781701000", "1795781701000"]])
        verdicts = judge(data)
        self.assertEqual(verdicts[READ_BACK].state, engine.HOLDS, verdicts[READ_BACK].details)
        self.assertEqual(verdicts[WRITTEN].state, engine.HOLDS, verdicts[WRITTEN].details)


class ServiceAwayTest(unittest.TestCase):
    """The AWS Emulator was stopped (the disturbance `provider_away`)."""

    def test_the_run_of_the_stop_failed_at_the_first_aws_task_after_three_attempts(self):
        data = healthy()
        put = task_rows(data, "team_a", STOPPED, "s3_put")
        self.assertEqual((put["status"], put["attempt"], put["max_attempts"]), ("Failed", 3, 3))
        self.assertEqual(task_rows(data, "team_a", STOPPED, "s3_list")["status"], "Skipped")
        self.assertEqual(stops(data, aws_emulator.NAME)["end"], "2026-11-27T10:23:45Z")
        # Each AWS task needs the emulator.
        self.assertEqual(workload.PROVIDER_SERVICES[aws_emulator.NAME],
                         (workload.AWS_WORKFLOW, tuple(task for task, _ in workload.AWS_TASKS)))

    def test_a_task_that_failed_before_its_last_attempt(self):
        data = healthy()
        task_rows(data, "team_a", STOPPED, "s3_put")["attempt"] = 2
        verdicts = judge(data)
        self.assertEqual(verdicts[AWAY].state, engine.BROKEN)
        self.assertIn("while standing-aws-emulator was stopped: s3_put failed after 2 attempt(s); "
                      "its retry policy gives 3: s3 put_object: dispatch failure",
                      verdicts[AWAY].details[0])
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS, verdicts[RUN_ONCE].details)

    def test_the_same_failure_with_no_stop_is_a_break(self):
        verdicts = judge(without_stops(healthy()))
        self.assertEqual(verdicts[RUN_ONCE].state, engine.BROKEN)
        self.assertIn("ended Failed, not Completed (s3_put: s3 put_object", verdicts[RUN_ONCE].details[0])
        self.assertIn("s3_put (s3) ended Failed, not Completed", verdicts[RUN_ONCE].details[1])
        self.assertEqual(verdicts[AWAY].state, engine.UNKNOWN)

    def test_the_stop_of_the_mysql_pod_does_not_explain_a_failed_aws_run(self):
        data = without_stops(healthy(), keep="standing-mysql")
        for row in task_rows(data, "team_a", "12:10"):
            row["run_status"] = "Failed"
        stops(data, "standing-mysql").update(start="2026-11-27T12:08:00Z", end="2026-11-27T12:13:45Z",
                                             settle_until="2026-11-27T12:23:45Z")
        task_rows(data, "team_a", "12:10", "s3_put").update(status="Failed", attempt=3, error="refused")
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("s3_put (s3) ended Failed, not Completed: refused", verdict.details[-1])

    def test_a_second_attempt_of_an_aws_task_next_to_the_stop_of_another_service(self):
        # No task of another provider changes while a service is stopped.
        data = without_stops(healthy(), keep="standing-mysql")
        stops(data, "standing-mysql").update(start="2026-11-27T12:08:00Z", end="2026-11-27T12:13:45Z",
                                             settle_until="2026-11-27T12:23:45Z")
        task_rows(data, "team_b", "12:10", "glue_table")["attempt"] = 2
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("glue_table (glue) took 2 attempts with no disturbance", verdict.details[-1])

    def test_two_snapshots_for_one_attempt_next_to_the_stop_break_it(self):
        data = healthy()
        set_result(data, "team_a", AFTER, lake_after=2)
        verdict = judge(data)[WRITTEN]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("the Iceberg table got 2 snapshots, the server recorded 1 attempt(s)",
                      verdict.details[0])
        # One snapshot for two attempts is what a lost attempt gives.
        set_result(data, "team_a", AFTER, lake_after=1)
        task_rows(data, "team_a", AFTER, "lake_append")["attempt"] = 2
        verdicts = judge(data)
        self.assertEqual(verdicts[WRITTEN].state, engine.HOLDS, verdicts[WRITTEN].details)
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS, verdicts[RUN_ONCE].details)


class ServiceBackTest(unittest.TestCase):
    def test_the_first_run_after_the_stop_found_a_new_emulator(self):
        data = healthy()
        result = task_rows(data, "team_a", AFTER, "done")["result"]
        self.assertEqual((result["lake_before"], result["lake_after"]), (0, 1))
        self.assertEqual(judge(data)[BACK].state, engine.HOLDS)

    def test_the_first_run_after_the_stop_found_no_bucket(self):
        data = healthy()
        for row in task_rows(data, "team_a", AFTER):
            row.update(run_status="Failed", result=None)
        task_rows(data, "team_a", AFTER, "s3_put").update(
            status="Failed", attempt=3, error="s3 put_object: service error: NoSuchBucket")
        verdicts = judge(data)
        self.assertEqual(verdicts[BACK].state, engine.BROKEN)
        self.assertIn("the first run after standing-aws-emulator was back at 2026-11-27T10:23:45Z: "
                      "ended Failed (s3_put: s3 put_object: service error: NoSuchBucket)",
                      verdicts[BACK].details[0])
        self.assertEqual(verdicts[RUN_ONCE].state, engine.BROKEN)

    def test_the_first_run_after_the_stop_read_back_another_row(self):
        data = healthy()
        set_result(data, "team_a", AFTER, athena_rows=[])
        verdict = judge(data)[BACK]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("after standing-aws-emulator was back at 2026-11-27T10:23:45Z", verdict.details[0])
        self.assertIn("s3_get read the rows []", verdict.details[0])

    def test_a_run_that_started_as_the_pod_became_ready_is_a_run_of_the_stop(self):
        # A Service sends connections to a new pod some seconds after it is ready.
        data = healthy()
        stops(data, aws_emulator.NAME).update(end="2026-11-27T10:24:50Z",
                                             settle_until="2026-11-27T10:34:50Z")
        for row in task_rows(data, "team_a", AFTER):
            row.update(run_status="Failed", result=None)
        task_rows(data, "team_a", AFTER, "s3_put").update(status="Failed", attempt=3, error="refused")
        verdicts = judge(data)
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS, verdicts[RUN_ONCE].details)
        self.assertEqual(verdicts[BACK].state, engine.HOLDS, verdicts[BACK].details)
        self.assertIn("2 runs were active in them; 2 failed", verdicts[AWAY].evidence)


if __name__ == "__main__":
    unittest.main()
