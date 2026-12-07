"""The chapter "Providers" (CLOACINA-T-1394): its rules on the recorded
snapshot and on changed copies of it, the fixture of the provider workflow,
the receiver, and the services of the provider tasks. Nothing here reaches a
server or a cluster: the receiver is run on localhost."""

from __future__ import annotations

import http.client
import importlib.util
import json
import os
import re
import sys
import tempfile
import types
import unittest
import urllib.error
import urllib.request

from suite import disturb, engine, mysql_pod, provider_services, receiver, rules, sources, workload
from suite.rules import capacity, failure, providers
from suite import aws_emulator  # noqa: E402  (CLOACINA-T-1396)

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
ROOT = HERE
for _ in range(5):
    ROOT = os.path.dirname(ROOT)
FIXTURE = os.path.join(ROOT, "examples", "fixtures", workload.PROVIDERS_PACKAGE)
# The namespace of the standing deployment: the fixture names the receiver by
# its address in the cluster, which holds the namespace.
NAMESPACE = disturb.NAMESPACE

RULES = ("providers.run_once", "providers.calls", "providers.retry", "providers.read_back",
         "providers.service_away", "providers.service_back")
AWAY, BACK = RULES[4:]
# Fire times of the recorded snapshot around a stopped service (the
# disturbance `provider_away`). The Postgres pod of the provider tasks was
# away from 10:26:00 to 10:31:45, and the receiver from 10:36:00 to 10:41:45.
# The run of team_a that fired in each stop failed at the first task that
# needs the service, after three attempts; the next run completed.
PG_STOPPED, PG_AFTER, RECEIVER_STOPPED, RECEIVER_AFTER = "10:30", "10:35", "10:40", "10:45"
# The fire times of the recorded snapshot, by what the receiver planned.
PLAIN, HTTP_503, SLACK_429, PAGERDUTY_500, REFUSED = "12:15", "12:10", "11:25", "11:40", "11:55"


def healthy():
    return sources.read_snapshot(HEALTHY)


def judge(data):
    registry = rules.load()
    snapshot = engine.Snapshot(data)
    return {rule.id: rule.judge(snapshot) for rule in registry.rules if rule.id in RULES}


def run_id(tenant, hhmm):
    return workload.provider_run_id(tenant, engine.parse_time(f"2026-11-27T{hhmm}:00Z"))


def task_rows(data, tenant, hhmm, task=None):
    """The rows of one run of the recorded snapshot, or the row of one task."""
    rows = [row for row in data["tenants"][tenant]["db"]["provider_tasks"]["rows"]
            if row["provider_run"] == run_id(tenant, hhmm)]
    if task is None:
        return rows
    return next(row for row in rows if row["task_name"].endswith(f"::{task}"))


def calls(data, tenant=None, hhmm=None, kind=None):
    return [record for record in data["receiver"]["body"]["records"]
            if (tenant is None or record["run"] == run_id(tenant, hhmm))
            and (kind is None or record["kind"] == kind)]


def set_result(data, tenant, hhmm, **values):
    for row in task_rows(data, tenant, hhmm):
        row["result"] = dict(row["result"], **values)


def kill_window(hhmm):
    return {"id": f"d-test-{hhmm}", "kind": "kill_agent", "target": "team_a pod x",
            "tenant": "team_a", "start": f"2026-11-27T{hhmm}:00Z", "end": f"2026-11-27T{hhmm}:30Z",
            "settle_until": f"2026-11-27T{hhmm}:59Z"}


def stops(data, service=None):
    """The `provider_away` lines of the recorded snapshot, or the line of
    one service."""
    found = [entry for entry in data["disturbances"] if entry["kind"] == "provider_away"]
    if service is None:
        return found
    return next(entry for entry in found if entry["service"] == service)


def without_stops(data, keep=None):
    """The snapshot with no stop of a service, or with the stop of `keep`
    only."""
    data["disturbances"] = [entry for entry in data["disturbances"]
                            if entry["kind"] != "provider_away" or entry.get("service") == keep]
    return data


# --- the fixture -----------------------------------------------------------------


def fake_cloaca(made):
    module = types.ModuleType("cloaca")

    def task(dependencies=None, **_kwargs):
        def decorate(fn):
            made.append({"id": fn.__name__, "dependencies": list(dependencies or []), "fn": fn})
            return fn
        return decorate

    def constructor(**kwargs):
        made.append(dict(kwargs))

    module.task = task
    module.constructor = constructor
    module.trigger = lambda **kwargs: (made.append({"trigger": kwargs}) or (lambda fn: fn))
    return module


def load_tasks():
    """The fixture's module with a stand-in for `cloaca`, what it declared in
    order, and the files it asked to make. No file is made."""
    made, linked = [], []
    path = os.path.join(FIXTURE, "workflow", workload.PROVIDERS_WORKFLOW, "tasks.py")
    saved = sys.modules.get("cloaca")
    sys.modules["cloaca"] = fake_cloaca(made)
    no_bytecode, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    link, os.link = os.link, lambda _source, target: linked.append(target)
    try:
        spec = importlib.util.spec_from_file_location("fixture_standing_providers", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    finally:
        os.link = link
        sys.dont_write_bytecode = no_bytecode
        if saved is None:
            del sys.modules["cloaca"]
        else:
            sys.modules["cloaca"] = saved
    return module, made, linked


class Context:
    def __init__(self, values=None):
        self.values = dict(values or {})

    def get(self, key, default=None):
        return self.values.get(key, default)

    def set(self, key, value):
        self.values[key] = value


def quiet(fn, context):
    with open(os.devnull, "w", encoding="utf-8") as sink:
        saved, sys.stdout = sys.stdout, sink
        try:
            return fn(context)
        finally:
            sys.stdout = saved


class FixtureTest(unittest.TestCase):
    def test_the_fixture_and_the_description_agree(self):
        tasks, made, _linked = load_tasks()
        self.assertEqual(tasks.WORKFLOW, workload.PROVIDERS_WORKFLOW)
        self.assertEqual(tasks.RESULT_KEY, workload.PROVIDERS_RESULT_KEY)
        self.assertEqual(tasks.RUN_KEY, workload.PROVIDERS_RUN_KEY)
        self.assertEqual(tasks.RECEIVER, receiver.host(NAMESPACE))
        self.assertEqual(tasks.run_id("team_a", "2026-11-27T12:15:00+00:00"), run_id("team_a", "12:15"))
        members = [(item["id"], re.match(r"cloacina-provider-([a-z]+)@", item["from_"]).group(1))
                   for item in made if "from_" in item]
        self.assertEqual(tuple(members), workload.PROVIDER_TASKS)
        self.assertEqual({provider for _task, provider in members},
                         {"postgres", "http", "slack", "fs", "duckdb", "pagerduty"})
        # One chain: each task waits for the task before it.
        steps = [item for item in made if "id" in item]
        self.assertEqual(steps[0]["dependencies"], [])
        for before, item in zip(steps, steps[1:]):
            self.assertEqual(item["dependencies"], [before["id"]], item["id"])
        self.assertEqual(steps[-1]["id"], "done")
        self.assertEqual([item["trigger"] for item in made if "trigger" in item],
                         [{"on": workload.PROVIDERS_WORKFLOW, "cron": "*/5 * * * *"}])

    def test_each_member_names_the_version_of_its_provider_and_the_manifest_bundles_it(self):
        _tasks, made, _linked = load_tasks()
        with open(os.path.join(FIXTURE, "package.toml"), encoding="utf-8") as handle:
            manifest = handle.read()
        for item in made:
            if "from_" not in item:
                continue
            name, pin = item["from_"].split("@")
            with open(os.path.join(ROOT, "providers", name, "Cargo.toml"), encoding="utf-8") as handle:
                version = re.search(r'^version = "([^"]+)"', handle.read(), re.M).group(1)
            self.assertEqual(pin, version, name)
            self.assertIn(f'{name} = {{ path = "__WORKSPACE__/providers/{name}" }}', manifest)

    def test_the_members_read_the_variables_the_bring_up_gives(self):
        _tasks, made, _linked = load_tasks()
        members = {item["id"]: item for item in made if "from_" in item}
        env = provider_services.tenant_env("team_a", NAMESPACE, provider_services.new_credentials())
        for item in members.values():
            for name in (item.get("grants") or {}).get("env", []):
                self.assertIn(name, env, item["id"])
            for target in (item.get("grants") or {}).get("http", []):
                self.assertEqual(target, receiver.host(NAMESPACE), item["id"])
        for name in ("HOST", "USER", "PASSWORD", "PORT", "DATABASE", "SSLMODE"):
            self.assertIn(f"POSTGRES_STANDING_{name}", env)
        # A native provider takes no grants; a WASM one names what it reaches.
        for task in ("pg_write", "pg_read", "duck_write", "duck_read"):
            self.assertEqual(members[task]["runtime"], "native")
            self.assertNotIn("grants", members[task])
        # The contract the rule `providers.retry` judges.
        self.assertIs(members["slack_post"]["config"]["retry_on_429"], True)
        self.assertNotIn("retry_on_429", members["page"]["config"])
        self.assertNotIn("retry_on_429", members["http_call"]["config"])
        self.assertIn(provider_services.PG_TABLE, members["pg_write"]["config"]["sql"])
        self.assertEqual(members["http_call"]["config"]["url"],
                         f"http://{receiver.host(NAMESPACE)}{receiver.HTTP_PREFIX}none")
        self.assertEqual(members["slack_post"]["config"]["api_url"] + "/chat.postMessage",
                         f"http://{receiver.host(NAMESPACE)}{receiver.SLACK_PATH}")
        self.assertEqual(members["page"]["config"]["events_url"],
                         f"http://{receiver.host(NAMESPACE)}{receiver.PAGERDUTY_PATH}")

    def test_the_module_asks_for_an_empty_file_at_each_path(self):
        tasks, made, linked = load_tasks()
        self.assertEqual(linked, [tasks.NOTE_PATH, tasks.ROWS_PATH])
        members = {item["id"]: item for item in made if "from_" in item}
        self.assertEqual(members["fs_write"]["config"]["path"], tasks.NOTE_PATH)
        self.assertEqual(members["fs_read"]["config"]["path"], tasks.NOTE_PATH)
        self.assertEqual(members["duck_write"]["config"]["path"], tasks.ROWS_PATH)
        self.assertIn(f"read_csv('{tasks.ROWS_PATH}'", members["duck_read"]["config"]["sql"])

    def test_seed_makes_a_file_once_and_keeps_one_that_is_there(self):
        tasks, _made, _linked = load_tasks()
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "rows.csv")
            tasks.seed(path, tasks.ROWS_HEADER)
            with open(path, encoding="utf-8") as handle:
                self.assertEqual(handle.read(), "run_id\n")
            tasks.seed(path, "other")
            with open(path, encoding="utf-8") as handle:
                self.assertEqual(handle.read(), "run_id\n")
            self.assertEqual(os.listdir(folder), ["rows.csv"])
            # A folder that is not there is not a failed import.
            tasks.seed(os.path.join(folder, "absent", "x"), "")

    def test_the_python_tasks_give_each_member_its_parameters_and_keep_its_answer(self):
        tasks, made, _linked = load_tasks()
        os.environ["CLOACINA_VAR_STANDING_TENANT"] = "team_a"
        self.addCleanup(os.environ.pop, "CLOACINA_VAR_STANDING_TENANT", None)
        run = run_id("team_a", "12:15")
        context = quiet(tasks.prepare, Context({"scheduled_time": "2026-11-27T12:15:00+00:00"}))
        self.assertEqual(context.get(workload.PROVIDERS_RUN_KEY), run)
        self.assertEqual(context.get("pg_write_params"), [run, "team_a"])
        self.assertEqual(context.get("pg_read_params"), [run])
        self.assertEqual(context.get("request_path"), f"{receiver.HTTP_PREFIX}{run}")
        self.assertEqual((context.get("message_text"), context.get("contents"),
                          context.get("incident_dedup_key")), (run, run, run))
        self.assertEqual(context.get("duck_write_params"), [run])
        # Each key a member reads is a key `prepare` writes.
        members = {item["id"]: item for item in made if "from_" in item}
        for task in ("pg_write", "pg_read", "duck_write"):
            self.assertIsNotNone(context.get(members[task]["config"]["params_key"]), task)
        # What the members put in the context.
        context.values.update(rows=[{"starts": 1}], status=200, json={"ok": True, "run": run},
                              ts="1795781707.300000", written_bytes=len(run))
        quiet(tasks.keep, context)
        self.assertEqual(context.get("contents"), "")
        context.values.update(contents=run, rows=[{"run_id": run}], file_path=tasks.ROWS_PATH,
                              dedup_key=run)
        quiet(tasks.collect, context)
        quiet(tasks.done, context)
        self.assertEqual(context.get(workload.PROVIDERS_RESULT_KEY), {
            "run": run, "postgres_starts": 1, "http_status": 200,
            "http_answer": {"ok": True, "run": run}, "slack_ts": "1795781707.300000",
            "fs_written_bytes": len(run), "fs_read": run, "duck_read": [run],
            "duck_file": tasks.ROWS_PATH, "paged": run})

    def test_a_run_by_hand_has_an_id_with_no_planned_error(self):
        tasks, _made, _linked = load_tasks()
        by_hand = tasks.run_id("team_a", None, now=1795781400.25)
        self.assertEqual(by_hand, "pv.team_a.m1795781400250")
        self.assertEqual(receiver.parse_run(by_hand), ("team_a", None))
        for kind in (receiver.HTTP, receiver.SLACK, receiver.PAGERDUTY):
            self.assertEqual(receiver.planned(kind, by_hand, 0), (None, None))


# --- the receiver ------------------------------------------------------------------


class ReceiverPlanTest(unittest.TestCase):
    def test_the_plan_is_the_minute_of_the_fire_time(self):
        self.assertEqual([receiver.minute_of(engine.parse_time(f"2026-11-27T11:{m:02d}:00Z"))
                          for m in (0, 5, 10, 25, 40, 55)], [0, 5, 10, 25, 40, 55])
        self.assertEqual(receiver.parse_run(run_id("team_a", "12:10")),
                         ("team_a", int(engine.parse_time("2026-11-27T12:10:00Z"))))
        self.assertEqual(receiver.parse_run("another text"), (None, None))
        self.assertEqual(receiver.planned(receiver.HTTP, run_id("team_a", HTTP_503), 0),
                         ("http_503", 503))
        self.assertEqual(receiver.planned(receiver.SLACK, run_id("team_a", SLACK_429), 0),
                         ("slack_429", 429))
        self.assertEqual(receiver.planned(receiver.PAGERDUTY, run_id("team_a", PAGERDUTY_500), 0),
                         ("pagerduty_500", 500))
        # Only the first call of the run, but for the 429 of PagerDuty.
        for kind, hhmm in ((receiver.HTTP, HTTP_503), (receiver.SLACK, SLACK_429),
                           (receiver.PAGERDUTY, PAGERDUTY_500)):
            self.assertEqual(receiver.planned(kind, run_id("team_a", hhmm), 1), (None, None))
        self.assertEqual(receiver.planned(receiver.PAGERDUTY, run_id("team_a", REFUSED), 3),
                         ("pagerduty_429", 429))
        # Another kind of call on the same fire time gets no error.
        self.assertEqual(receiver.planned(receiver.SLACK, run_id("team_a", HTTP_503), 0), (None, None))
        self.assertEqual(receiver.planned(receiver.HTTP, run_id("team_a", PLAIN), 0), (None, None))
        self.assertEqual(receiver.planned_names(receiver.PAGERDUTY, run_id("team_a", REFUSED)),
                         ["pagerduty_429"])

    def test_each_hour_has_each_planned_error_once(self):
        hour = engine.parse_time("2026-11-27T11:00:00Z")
        seen = []
        for slot in range(12):
            run = workload.provider_run_id("team_a", hour + slot * 300)
            for kind in (receiver.HTTP, receiver.SLACK, receiver.PAGERDUTY):
                seen.extend(receiver.planned_names(kind, run))
        self.assertEqual(sorted(seen), sorted(receiver.FAULTS))


class ReceiverStoreTest(unittest.TestCase):
    def take(self, store, kind, run, token="tok-1", now=None):
        if kind == receiver.HTTP:
            return store.take(f"{receiver.HTTP_PREFIX}{run}", {"Authorization": f"Bearer {token}"},
                              json.dumps({"run": run}).encode(), now=now)
        if kind == receiver.SLACK:
            return store.take(receiver.SLACK_PATH, {"Authorization": f"Bearer {token}"},
                              json.dumps({"channel": "C0STANDING", "text": run}).encode(), now=now)
        return store.take(receiver.PAGERDUTY_PATH, {}, json.dumps(
            {"routing_key": token, "event_action": "trigger", "dedup_key": run}).encode(), now=now)

    def test_a_call_gets_the_answer_its_provider_reads(self):
        store = receiver.Store()
        run = run_id("team_a", PLAIN)
        status, _extra, body = self.take(store, receiver.HTTP, run)
        self.assertEqual((status, body), (200, {"ok": True, "run": run, "call": 1}))
        status, _extra, body = self.take(store, receiver.SLACK, run, now=1795781706.3)
        self.assertEqual((status, body["ok"], body["ts"]), (200, True, "1795781706.300000"))
        status, _extra, body = self.take(store, receiver.PAGERDUTY, run)
        self.assertEqual((status, body["status"], body["dedup_key"]), (202, "success", run))
        kept = store.since(0)
        self.assertEqual([(r["kind"], r["run"], r["tenant"], r["answered"], r["fault"]) for r in kept],
                         [("http", run, "team_a", 200, None), ("slack", run, "team_a", 200, None),
                          ("pagerduty", run, "team_a", 202, None)])
        # A record holds a digest of the credential, never its value.
        self.assertEqual({r["credential"] for r in kept}, {receiver.digest("tok-1")})
        self.assertNotIn("tok-1", json.dumps(kept))

    def test_a_planned_error_is_answered_once_and_recorded(self):
        store = receiver.Store()
        run = run_id("team_b", SLACK_429)
        status, extra, body = self.take(store, receiver.SLACK, run)
        self.assertEqual((status, extra), (429, {"Retry-After": str(receiver.RETRY_AFTER_SECONDS)}))
        self.assertIn(capacity.PLANNED_FAILURE, body["error"])
        self.assertEqual(self.take(store, receiver.SLACK, run)[0], 200)
        self.assertEqual([r["fault"] for r in store.since(0)], ["slack_429", None])
        run = run_id("team_b", REFUSED)
        self.assertEqual([self.take(store, receiver.PAGERDUTY, run)[0] for _ in range(2)], [429, 429])
        run = run_id("team_b", HTTP_503)
        self.assertEqual([self.take(store, receiver.HTTP, run)[0] for _ in range(2)], [503, 200])

    def test_a_call_with_no_credential_and_a_path_of_no_provider(self):
        store = receiver.Store()
        store.take(f"{receiver.HTTP_PREFIX}{run_id('team_a', PLAIN)}", {}, b"")
        self.assertIsNone(store.since(0)[0]["credential"])
        status, _extra, _body = store.take("/alerts", {}, b"not json")
        self.assertEqual(status, 404)
        self.assertEqual(store.since(0)[1]["kind"], "unknown")

    def test_the_file_keeps_the_calls_and_the_older_half_goes_at_the_limit(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "calls.jsonl")
            store = receiver.Store(path, limit=4)
            run = run_id("team_a", HTTP_503)
            self.take(store, receiver.HTTP, run)
            # A receiver that starts again on the same file knows the first call.
            again = receiver.Store(path, limit=4)
            self.assertEqual(self.take(again, receiver.HTTP, run)[0], 200)
            for number in range(3):
                self.take(again, receiver.HTTP, f"pv.team_a.m{number}")
            self.assertEqual(len(again.since(0)), 3)
            with open(path, encoding="utf-8") as handle:
                self.assertEqual(len(handle.read().splitlines()), 3)

    def test_it_serves_the_calls_over_http(self):
        store = receiver.Store()
        server = receiver.serve(store, "127.0.0.1", 0)
        base = f"http://127.0.0.1:{server.server_address[1]}"
        run = run_id("team_c", HTTP_503)
        try:
            def post():
                request = urllib.request.Request(f"{base}{receiver.HTTP_PREFIX}{run}", method="POST",
                                                 data=b"{}")
                request.add_header("Authorization", "Bearer tok-c")
                try:
                    with urllib.request.urlopen(request, timeout=5) as answer:
                        return answer.status
                except urllib.error.HTTPError as exc:
                    return exc.code

            self.assertEqual([post(), post()], [503, 200])
            with urllib.request.urlopen(f"{base}/health", timeout=5) as answer:
                self.assertEqual(json.loads(answer.read()), {"ok": True})
            data = sources.collect(rules.load(), None, None, {}, now=store.started_at + 1,
                                   receiver_url=f"{base}{receiver.PATH}")
        finally:
            server.shutdown()
            server.server_close()
        snapshot = engine.Snapshot(data)
        started, by_run = providers.calls_by_run(snapshot)
        self.assertEqual(started, store.started_at)
        self.assertEqual([r["answered"] for r in by_run[("http", run)]], [503, 200])
        self.assertNotIn("receiver", sources.collect(rules.load(), None, None, {}, now=1.0))

    def test_it_reads_a_chunked_body(self):
        # A WASM member sends its body chunked, with no Content-Length: the
        # Slack and PagerDuty members name the run in the body.
        store = receiver.Store()
        server = receiver.serve(store, "127.0.0.1", 0)
        run = run_id("team_a", PLAIN)
        calls = ((receiver.SLACK_PATH, {"channel": "C0STANDING", "text": run}),
                 (receiver.PAGERDUTY_PATH, {"routing_key": "key-1", "dedup_key": run,
                                            "event_action": "trigger"}))
        try:
            for path, body in calls:
                connection = http.client.HTTPConnection("127.0.0.1", server.server_address[1],
                                                        timeout=5)
                data = json.dumps(body).encode("utf-8")
                connection.request("POST", path, body=iter([data[:10], data[10:]]),
                                   headers={"Content-Type": "application/json",
                                            "Authorization": "Bearer tok-a"},
                                   encode_chunked=True)
                answer = json.loads(connection.getresponse().read())
                connection.close()
                if path == receiver.PAGERDUTY_PATH:
                    self.assertEqual(answer["dedup_key"], run)
        finally:
            server.shutdown()
            server.server_close()
        kept = store.since(0)
        self.assertEqual([(r["kind"], r["run"]) for r in kept],
                         [(receiver.SLACK, run), (receiver.PAGERDUTY, run)])
        self.assertEqual(kept[1]["credential"], receiver.digest("key-1"))

    def test_the_manifests_run_this_file_on_the_agent_image(self):
        items = receiver.manifests(NAMESPACE, "registry.example/agent@sha256:1", "print()")
        self.assertEqual([item["kind"] for item in items], ["ConfigMap", "Deployment", "Service"])
        container = items[1]["spec"]["template"]["spec"]["containers"][0]
        self.assertEqual(container["command"][:2], [workload.AGENT_PYTHON, "/receiver/receiver.py"])
        self.assertEqual(items[0]["data"], {"receiver.py": "print()"})
        # Another script is another pod template: the pod starts again.
        other = receiver.manifests(NAMESPACE, "registry.example/agent@sha256:1", "print(1)")
        self.assertNotEqual(items[1]["spec"]["template"]["metadata"]["annotations"],
                            other[1]["spec"]["template"]["metadata"]["annotations"])
        self.assertEqual(items[2]["spec"]["ports"][0]["port"], receiver.PORT)
        self.assertEqual(receiver.host(NAMESPACE),
                         "standing-receiver.cloacina-bdd-standing.svc.cluster.local:8091")


# --- the services ------------------------------------------------------------------


class ServicesTest(unittest.TestCase):
    def test_a_credential_that_is_there_is_kept(self):
        first = provider_services.new_credentials()
        self.assertEqual(sorted(first), sorted(provider_services.CREDENTIALS))
        for value in first.values():
            self.assertRegex(value, provider_services.CREDENTIAL)
        self.assertEqual(provider_services.new_credentials(first), first)
        changed = provider_services.new_credentials(dict(first, SLACK_STANDING_TOKEN="not hex"))
        self.assertNotEqual(changed["SLACK_STANDING_TOKEN"], "not hex")
        self.assertEqual(changed["HTTP_STANDING_TOKEN"], first["HTTP_STANDING_TOKEN"])

    def test_the_tenant_environment_names_the_tenants_own_database(self):
        credentials = provider_services.new_credentials()
        env = provider_services.tenant_env("team_b", NAMESPACE, credentials)
        self.assertEqual(env["POSTGRES_STANDING_HOST"],
                         "standing-providers-pg.cloacina-bdd-standing.svc.cluster.local")
        self.assertEqual((env["POSTGRES_STANDING_USER"], env["POSTGRES_STANDING_DATABASE"]),
                         ("sp_team_b", "sp_team_b"))
        self.assertEqual(env["POSTGRES_STANDING_PASSWORD"], credentials["POSTGRES_STANDING_PASSWORD"])
        with self.assertRaises(ValueError):
            provider_services.pg_name("team-b; DROP")

    def test_the_setup_script_makes_a_role_a_database_and_a_table_for_each_tenant(self):
        passwords = {"team_a": "a" * 32, "team_b": "b" * 32}
        sql = provider_services.setup_sql(passwords)
        for line in ("ALTER ROLE sp_team_a PASSWORD 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';",
                     "REVOKE CONNECT ON DATABASE sp_team_b FROM PUBLIC;",
                     "\\connect sp_team_b",
                     "ALTER TABLE provider_marks OWNER TO sp_team_b;"):
            self.assertIn(line, sql)
        self.assertEqual(sql.count("CREATE TABLE IF NOT EXISTS provider_marks"), 2)
        self.assertEqual(sql.count("\\gexec"), 4)
        with self.assertRaises(ValueError):
            provider_services.setup_sql({"team_a": "x'; DROP ROLE postgres; --"})
        # The script goes to psql on stdin: it holds the passwords.
        args = provider_services.setup_args(NAMESPACE)
        self.assertEqual(args[:4], ["exec", "-i", "-n", NAMESPACE])
        self.assertEqual(args[-2:], ["-f", "-"])
        self.assertNotIn("a" * 32, " ".join(args))

    def test_the_pod_runs_the_setup_script_on_a_new_data_folder(self):
        items = provider_services.postgres_manifests(NAMESPACE, "c" * 32, "SELECT 1;\n")
        self.assertEqual([item["kind"] for item in items], ["Secret", "Deployment", "Service"])
        self.assertEqual(items[0]["stringData"], {"POSTGRES_PASSWORD": "c" * 32,
                                                 provider_services.PG_INIT_FILE: "SELECT 1;\n"})
        spec = items[1]["spec"]["template"]["spec"]
        mounts = {m["name"]: m["mountPath"] for m in spec["containers"][0]["volumeMounts"]}
        self.assertEqual(mounts["init"], "/docker-entrypoint-initdb.d")
        self.assertEqual(items[1]["spec"]["strategy"], {"type": "Recreate"})
        self.assertNotIn("c" * 32, json.dumps(items[1]))

    def test_the_agents_reach_the_receiver_and_the_suites_postgres_only(self):
        policy = provider_services.agent_egress_policy("team_a", NAMESPACE)
        self.assertEqual(policy["metadata"]["namespace"], workload.agent_namespace("team_a"))
        reached = [(rule["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
                    rule["ports"][0]["port"]) for rule in policy["spec"]["egress"]]
        self.assertEqual(reached, [(receiver.NAME, receiver.PORT),
                                   (provider_services.PG, provider_services.PG_PORT),
                                   # CLOACINA-T-1396: the relay of the AWS Emulator.
                                   (aws_emulator.NAME, aws_emulator.PORT)])
        # Not the deployment's own Postgres (`tenants.probe_reach`).
        self.assertNotIn("postgresql", json.dumps(policy))


class FakeWorld:
    """The parts of a `StandingWorld` the bring-up of the provider services
    uses, with no cluster: the Secrets it finds, and what it applies and runs."""

    def __init__(self, secrets):
        self.ns = NAMESPACE
        self.tenants = ("team_a", "team_b")
        self.provider_passwords = {}
        self.secrets = secrets
        self.applied, self.ran, self.stdin = [], [], []

    def _secret_data(self, name, namespace):
        return dict(self.secrets.get((namespace, name), {}))

    def _apply(self, items, what):
        self.applied.append((what, items))

    def kubectl(self, *args, **_kwargs):
        self.ran.append(args)

    def _kubectl_stdin(self, args, text):
        self.stdin.append((args, text))
        return types.SimpleNamespace(returncode=0, stderr="")


class BringUpTest(unittest.TestCase):
    def setUp(self):
        sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(HERE))))
        self.addCleanup(sys.path.pop, 0)
        from bdd.standing_world import StandingWorld
        self.world_class = StandingWorld

    def test_the_first_bring_up_makes_the_credentials_and_a_later_one_keeps_them(self):
        world = FakeWorld({})
        self.assertEqual(self.world_class.ensure_tenant_env(world), ["team_a", "team_b"])
        what, items = world.applied[0]
        self.assertEqual(what, "the agents' environment of team_a")
        self.assertEqual([item["kind"] for item in items],
                         ["Namespace", "Secret", "NetworkPolicy", "NetworkPolicy"])
        made = items[1]["stringData"]
        self.assertEqual(made["CLOACINA_VAR_STANDING_TENANT"], "team_a")
        self.assertEqual(made["POSTGRES_STANDING_USER"], "sp_team_a")
        self.assertEqual(world.provider_passwords["team_a"], made["POSTGRES_STANDING_PASSWORD"])
        # The Secret that is there now: no tenant changes, no agent restarts.
        again = FakeWorld({(workload.agent_namespace(tenant), workload.TENANT_ENV_SECRET):
                           items[1]["stringData"]
                           for tenant, (_what, items) in zip(world.tenants, world.applied)})
        self.assertEqual(self.world_class.ensure_tenant_env(again), [])
        self.assertEqual(again.provider_passwords, world.provider_passwords)
        # A Secret of an older bring-up, with the reactor's variables only.
        older = FakeWorld({(workload.agent_namespace("team_a"), workload.TENANT_ENV_SECRET):
                           workload.tenant_env("team_a", NAMESPACE)})
        self.assertEqual(self.world_class.ensure_tenant_env(older), ["team_a", "team_b"])

    def test_the_services_get_the_passwords_of_the_tenants_on_stdin(self):
        world = FakeWorld({})
        self.world_class.ensure_tenant_env(world)
        world.applied.clear()
        with open(os.devnull, "w", encoding="utf-8") as sink:
            saved, sys.stdout = sys.stdout, sink
            try:
                self.world_class.deploy_provider_services(world, "registry.example/agent@sha256:1")
            finally:
                sys.stdout = saved
        self.assertEqual([what for what, _items in world.applied],
                         ["the provider receiver", "the Postgres pod of the provider tasks"])
        script = world.applied[0][1][0]["data"]["receiver.py"]
        self.assertIn("def planned(kind, run, earlier):", script)
        self.assertEqual([args[:2] for args in world.ran],
                         [("rollout", "status"), ("rollout", "status")])
        (args, sql), = world.stdin
        self.assertEqual(args, provider_services.setup_args(NAMESPACE))
        self.assertEqual(sql, provider_services.setup_sql(world.provider_passwords))
        self.assertEqual(world.applied[1][1][0]["stringData"][provider_services.PG_INIT_FILE], sql)


    def test_the_suites_own_compilers_get_the_long_build_time_limit(self):
        from suite.tests import test_compilers
        self.assertEqual(self.world_class.compiler_build_timeout_s,
                         workload.COMPILER_BUILD_TIMEOUT_S)
        fake = test_compilers.FakeWorld([], chart_compilers=False, tenants=("team_a",))
        fake.provision("registry.example/compiler@sha256:1")
        args = fake.applied[0][1]["spec"]["template"]["spec"]["containers"][0]["args"]
        self.assertNotIn("--build-timeout-s", args)
        fake = test_compilers.FakeWorld([], chart_compilers=False, tenants=("team_a",))
        fake.world.compiler_build_timeout_s = workload.COMPILER_BUILD_TIMEOUT_S
        fake.provision("registry.example/compiler@sha256:1")
        args = fake.applied[0][1]["spec"]["template"]["spec"]["containers"][0]["args"]
        self.assertEqual(args[-2:], ["--build-timeout-s", "3600"])
        package = next(p for p in workload.PACKAGES if p.name == workload.PROVIDERS_PACKAGE)
        self.assertGreater(package.build_timeout_s, workload.COMPILER_BUILD_TIMEOUT_S)


# --- the rules ---------------------------------------------------------------------


class HealthyTest(unittest.TestCase):
    def test_each_rule_holds_and_says_what_it_read(self):
        verdicts = judge(healthy())
        for rule_id, text in {
            "providers.run_once": "14 runs, each provider task once for each attempt; "
                                  "10 ended completed, 2 failed on the planned 429, "
                                  "2 failed while a service was stopped",
            # The run of 10:35 started before the new receiver: it is not counted.
            "providers.calls": "33 provider tasks: the receiver got one call for each attempt",
            "providers.retry": "7 planned errors of the receiver",
            "providers.read_back": "postgres 10, fs 9, duckdb 9; 2 pairs ran on two agents",
            AWAY: "2 stop(s) of standing-providers-pg, standing-receiver: 2 runs were active in "
                  "them; 2 failed at the stopped service after the attempts of the retry policy, "
                  "0 completed",
            # For each stop: the next run of team_a, and the first runs the
            # snapshot holds of team_b (it fails on the planned 429) and team_c.
            BACK: "6 first runs after 2 stop(s) of standing-providers-pg, standing-receiver",
        }.items():
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS, verdicts[rule_id].details)
            self.assertIn(text, verdicts[rule_id].evidence)

    def test_the_recorded_calls_are_what_the_receiver_plans(self):
        data = healthy()
        for record in calls(data):
            earlier = [r for r in calls(data) if r["kind"] == record["kind"]
                       and r["run"] == record["run"] and r["received_at"] < record["received_at"]]
            name, status = receiver.planned(record["kind"], record["run"], len(earlier))
            self.assertEqual(record["fault"], name, record)
            if name:
                self.assertEqual(record["answered"], status, record)

    def test_a_run_that_has_not_settled_is_not_judged(self):
        data = healthy()
        for tenant in data["tenants"]:
            for row in data["tenants"][tenant]["db"]["provider_tasks"]["rows"]:
                row["run_completed_at"] = "2026-11-27T12:19:30.000"
        for verdict in judge(data).values():
            self.assertEqual(verdict.state, engine.UNKNOWN, verdict.evidence)


class RunOnceTest(unittest.TestCase):
    def test_a_run_that_failed_with_no_planned_refusal(self):
        data = healthy()
        for row in task_rows(data, "team_a", PLAIN):
            row["run_status"] = "Failed"
        task_rows(data, "team_a", PLAIN, "duck_read").update(
            status="Failed", attempt=4, error="database `:memory:`: IO Error")
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("ended Failed, not Completed (duck_read: database `:memory:`: IO Error)",
                      verdict.details[0])
        self.assertIn("duck_read (duckdb) ended Failed, not Completed", verdict.details[1])

    @staticmethod
    def as_the_server_writes_a_refused_run(data, tenant):
        """The rows of the planned refusal as the standing deployment wrote
        them (CLOACINA-T-1418): `done` has no trigger rule, so it runs after
        the failed `page` and ends last, with a context that holds none of the
        run's keys; the run's context is that one. Each other task's own
        context has them."""
        for row in task_rows(data, tenant, REFUSED):
            ran = row["status"] == "Completed" or row["task_name"].endswith("::done")
            row.update(task_run=row["provider_run"] if ran else None,
                       task_scheduled_time=row["scheduled_time"] if ran else None,
                       task_result=row["result"] if ran else None)
        done = task_rows(data, tenant, REFUSED, "done")
        done.update(status="Completed", completed_at="2026-11-27T11:55:16.000",
                    task_run=None, task_scheduled_time=None, task_result={"paged": None})
        for row in task_rows(data, tenant, REFUSED):
            row.update(provider_run=None, scheduled_time=None, result={"paged": None})

    def test_a_refused_run_whose_context_is_that_of_a_task_after_the_failed_page(self):
        data = healthy()
        for tenant in ("team_a", "team_b"):
            self.as_the_server_writes_a_refused_run(data, tenant)
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("2 failed on the planned 429", verdict.evidence)

    def test_a_refused_run_that_completed_with_its_context_after_the_page(self):
        data = healthy()
        for row in task_rows(data, "team_b", REFUSED):
            row["run_status"] = "Completed"
        task_rows(data, "team_b", REFUSED, "page").update(status="Completed")
        self.as_the_server_writes_a_refused_run(data, "team_b")
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("ended Completed, not Failed", verdict.details[0])

    def test_a_planned_refusal_with_no_judged_run_is_a_fault(self):
        data = healthy()
        rows = data["tenants"]["team_b"]["db"]["provider_tasks"]["rows"]
        rows[:] = [row for row in rows if row["provider_run"] != run_id("team_b", REFUSED)]
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn(f"{run_id('team_b', REFUSED)}: the receiver answered the planned 429, "
                      "and no ended run of that id is judged", verdict.details)

    def test_a_run_of_the_planned_refusal_that_completed(self):
        data = healthy()
        for row in task_rows(data, "team_b", REFUSED):
            row["run_status"] = "Completed"
        task_rows(data, "team_b", REFUSED, "page").update(status="Completed", attempt=2)
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("ended Completed, not Failed", verdict.details[0])
        self.assertIn("page (pagerduty) ended Completed, not Failed", verdict.details[1])

    def test_a_second_attempt_with_no_disturbance(self):
        data = healthy()
        task_rows(data, "team_a", PLAIN, "fs_write").update(attempt=2, error="write: timed out")
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("fs_write (fs) took 2 attempts with no disturbance: write: timed out",
                      verdict.details[0])

    def test_a_second_attempt_next_to_a_killed_agent_is_not_a_fault(self):
        data = healthy()
        task_rows(data, "team_a", PLAIN, "fs_write").update(attempt=2)
        set_result(data, "team_a", PLAIN, postgres_starts=2)
        data["disturbances"].append(kill_window("12:15"))
        self.assertEqual(judge(data)["providers.run_once"].state, engine.HOLDS)

    def test_more_rows_than_attempts_of_the_postgres_task(self):
        data = healthy()
        set_result(data, "team_c", PLAIN, postgres_starts=2)
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("pg_write wrote 2 rows, the server recorded 1 attempt(s)", verdict.details[0])

    def test_a_run_that_failed_at_its_first_provider_task_has_two_lines(self):
        data = healthy()
        failed = False
        for row in task_rows(data, "team_c", PLAIN):
            row["run_status"] = "Failed"
            if row["task_name"].endswith("::pg_write"):
                row.update(status="Failed", attempt=4, error="connection `standing`: refused")
                failed = True
            elif failed:
                row.update(status="Skipped", attempt=1, fleet_agent_id=None, started_at=None,
                           completed_at=None)
        set_result(data, "team_c", PLAIN, postgres_starts=None)
        data["receiver"]["body"]["records"] = [r for r in calls(data)
                                               if r["run"] != run_id("team_c", PLAIN)]
        verdicts = judge(data)
        self.assertEqual(verdicts["providers.run_once"].state, engine.BROKEN)
        self.assertEqual(len(verdicts["providers.run_once"].details), 2)
        self.assertIn("pg_write (postgres) ended Failed, not Completed: connection `standing`: "
                      "refused", verdicts["providers.run_once"].details[1])
        # The tasks that never started made no call: that is not a fault.
        self.assertEqual(verdicts["providers.calls"].state, engine.HOLDS)

    def test_a_provider_task_with_no_row(self):
        data = healthy()
        rows = data["tenants"]["team_c"]["db"]["provider_tasks"]["rows"]
        rows.remove(task_rows(data, "team_c", PLAIN, "duck_write"))
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("no task duck_write (duckdb)", verdict.details[0])

    def test_no_run_yet_and_the_database_away(self):
        data = healthy()
        for tenant in data["tenants"]:
            data["tenants"][tenant]["db"]["provider_tasks"]["rows"] = []
        self.assertEqual(judge(data)["providers.run_once"].state, engine.UNKNOWN)
        data["tenants"]["team_a"]["db"]["provider_tasks"] = {"error": "connection refused"}
        self.assertEqual(judge(data)["providers.run_once"].state, engine.UNKNOWN)


class CallsTest(unittest.TestCase):
    def test_an_attempt_with_no_call(self):
        data = healthy()
        data["receiver"]["body"]["records"].remove(calls(data, "team_a", PLAIN, "slack")[0])
        verdict = judge(data)["providers.calls"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("the receiver got 0 slack call(s), the server recorded 1 attempt(s) of "
                      "slack_post", verdict.details[0])

    def test_two_calls_in_one_attempt(self):
        data = healthy()
        again = dict(calls(data, "team_b", PLAIN, "pagerduty")[0])
        again["received_at"] += 0.4
        data["receiver"]["body"]["records"].append(again)
        verdict = judge(data)["providers.calls"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("the receiver got 2 pagerduty call(s), the server recorded 1 attempt(s) of page",
                      verdict.details[0])

    def test_a_call_with_no_credential(self):
        data = healthy()
        calls(data, "team_c", PLAIN, "http")[0]["credential"] = None
        verdict = judge(data)["providers.calls"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("a http call came with no credential", verdict.details[0])

    def test_a_count_next_to_a_disturbance_is_not_a_fault(self):
        data = healthy()
        data["receiver"]["body"]["records"].remove(calls(data, "team_a", PLAIN, "slack")[0])
        data["disturbances"].append(kill_window("12:15"))
        self.assertEqual(judge(data)["providers.calls"].state, engine.HOLDS)

    def test_a_run_older_than_the_receiver_is_not_counted(self):
        data = healthy()
        data["receiver"]["body"]["started_at"] = engine.parse_time("2026-11-27T12:12:00Z")
        data["receiver"]["body"]["records"] = [
            record for record in calls(data)
            if record["received_at"] >= data["receiver"]["body"]["started_at"]]
        verdict = judge(data)["providers.calls"]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("9 provider tasks", verdict.evidence)
        data["receiver"]["body"]["started_at"] = engine.parse_time("2026-11-27T12:19:00Z")
        self.assertEqual(judge(data)["providers.calls"].state, engine.UNKNOWN)

    def test_the_receiver_away_is_cannot_judge(self):
        data = healthy()
        data["receiver"] = {"error": "URLError: connection refused"}
        verdicts = judge(data)
        self.assertEqual(verdicts["providers.calls"].state, engine.UNKNOWN)
        self.assertEqual(verdicts["providers.retry"].state, engine.UNKNOWN)
        self.assertIn("the provider receiver is away", verdicts["providers.calls"].evidence)
        del data["receiver"]
        self.assertIn("was not read", judge(data)["providers.calls"].evidence)
        # The rules that read the database only still judge.
        self.assertEqual(judge(data)["providers.run_once"].state, engine.HOLDS)
        self.assertEqual(judge(data)["providers.read_back"].state, engine.HOLDS)


class RetryTest(unittest.TestCase):
    def test_a_503_with_no_second_call(self):
        data = healthy()
        data["receiver"]["body"]["records"].remove(calls(data, "team_a", HTTP_503, "http")[1])
        task_rows(data, "team_a", HTTP_503, "http_call").update(status="Failed", attempt=1)
        verdict = judge(data)["providers.retry"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("http_call after http_503: no second call; the task is Failed after "
                      "1 attempt(s)", verdict.details[0])

    def test_a_retry_before_the_retry_after_time(self):
        data = healthy()
        first, second = calls(data, "team_a", SLACK_429, "slack")
        second["received_at"] = first["received_at"] + 1.2
        verdict = judge(data)["providers.retry"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("slack_post after slack_429: the retry came after 1.2 s, before the "
                      "Retry-After time of 5 s", verdict.details[0])
        # A 500 has no Retry-After: its retry comes when the policy says.
        first, second = calls(data, "team_a", PAGERDUTY_500, "pagerduty")
        self.assertLess(second["received_at"] - first["received_at"], receiver.RETRY_AFTER_SECONDS)
        self.assertEqual(len(verdict.details), 1)

    def test_a_429_with_retry_on_429_not_set_that_was_retried(self):
        data = healthy()
        again = dict(calls(data, "team_a", REFUSED, "pagerduty")[0])
        again["received_at"] += 5.5
        data["receiver"]["body"]["records"].append(again)
        task_rows(data, "team_a", REFUSED, "page")["attempt"] = 2
        verdict = judge(data)["providers.retry"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("page after pagerduty_429: 2 call(s) and 2 attempt(s); a 429 with "
                      "`retry_on_429` not set is never retried", verdict.details[0])

    def test_a_task_that_did_not_complete_after_its_retry(self):
        data = healthy()
        task_rows(data, "team_b", HTTP_503, "http_call")["status"] = "Failed"
        verdict = judge(data)["providers.retry"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("http_call after http_503: the task is Failed, not Completed", verdict.details[0])

    def test_no_planned_error_yet(self):
        data = healthy()
        keep = {run_id(tenant, PLAIN) for tenant in data["tenants"]}
        for tenant in data["tenants"]:
            source = data["tenants"][tenant]["db"]["provider_tasks"]
            source["rows"] = [row for row in source["rows"] if row["provider_run"] in keep]
        verdicts = judge(data)
        self.assertEqual(verdicts["providers.retry"].state, engine.UNKNOWN)
        self.assertEqual(verdicts["providers.calls"].state, engine.HOLDS)


class ReadBackTest(unittest.TestCase):
    def test_a_read_on_the_same_agent_that_gave_another_text(self):
        data = healthy()
        set_result(data, "team_a", PLAIN, fs_read="")
        verdict = judge(data)["providers.read_back"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn(f"fs_read gave '' after fs_write wrote '{run_id('team_a', PLAIN)}', both on "
                      "agent agent-a1", verdict.details[0])

    def test_a_read_on_the_other_agent_is_not_counted(self):
        data = healthy()
        # In the recording, team_a's DuckDB read of 12:15 ran on the other
        # agent and gave the run before.
        result = task_rows(data, "team_a", PLAIN, "duck_read")["result"]
        self.assertEqual(result["duck_read"], [run_id("team_a", HTTP_503)])
        self.assertNotEqual(task_rows(data, "team_a", PLAIN, "duck_read")["fleet_agent_id"],
                            task_rows(data, "team_a", PLAIN, "duck_write")["fleet_agent_id"])
        self.assertEqual(judge(data)["providers.read_back"].state, engine.HOLDS)
        # The same answer with both tasks on one agent is a fault.
        task_rows(data, "team_a", PLAIN, "duck_read")["fleet_agent_id"] = "agent-a1"
        verdict = judge(data)["providers.read_back"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("duck_read gave", verdict.details[0])

    def test_the_postgres_query_that_found_no_row(self):
        data = healthy()
        set_result(data, "team_b", PLAIN, postgres_starts=0)
        verdict = judge(data)["providers.read_back"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("pg_read found 0 rows of the run after pg_write", verdict.details[0])

    def test_every_pair_on_two_agents_is_cannot_judge(self):
        data = healthy()
        for tenant in data["tenants"]:
            for row in data["tenants"][tenant]["db"]["provider_tasks"]["rows"]:
                if row["task_name"].endswith("::fs_read") and row["fleet_agent_id"]:
                    row["fleet_agent_id"] = "agent-other"
        verdict = judge(data)["providers.read_back"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("fs 0", verdict.evidence)


def stop_over(data, service, hhmm):
    """One more stop of `service`, over the first seconds of the runs that
    fired at `hhmm`: the service was back while those runs were active."""
    hour, minute = (int(part) for part in hhmm.split(":"))
    entry = dict(stops(data, service), id=f"d-test-{service}",
                 start=f"2026-11-27T{hour:02d}:{minute - 2:02d}:00Z", end=f"2026-11-27T{hhmm}:04Z",
                 settle_until=f"2026-11-27T{hour:02d}:{minute + 4:02d}:04Z")
    data["disturbances"].append(entry)
    return entry


class ServiceAwayTest(unittest.TestCase):
    """A service of the provider tasks was stopped (the disturbance
    `provider_away`)."""

    def test_the_run_of_each_stop_failed_at_the_first_task_that_needs_the_service(self):
        data = healthy()
        write = task_rows(data, "team_a", PG_STOPPED, "pg_write")
        self.assertEqual((write["status"], write["attempt"], write["max_attempts"]), ("Failed", 3, 3))
        self.assertEqual(task_rows(data, "team_a", PG_STOPPED, "http_call")["status"], "Skipped")
        # With the receiver away, the Postgres tasks of the run completed.
        call = task_rows(data, "team_a", RECEIVER_STOPPED, "http_call")
        self.assertEqual((call["status"], call["attempt"]), ("Failed", 3))
        for task in ("pg_write", "pg_read"):
            row = task_rows(data, "team_a", RECEIVER_STOPPED, task)
            self.assertEqual((row["status"], row["attempt"]), ("Completed", 1))
        # The receiver that came back is a new pod: it holds no earlier call.
        started = data["receiver"]["body"]["started_at"]
        self.assertGreater(started, engine.parse_time("2026-11-27T10:41:00Z"))
        self.assertTrue(all(record["received_at"] > started for record in calls(data)))

    def test_the_services_and_their_tasks_are_those_of_the_workload(self):
        self.assertEqual(workload.PROVIDER_SERVICES[provider_services.PG],
                         (workload.PROVIDERS_WORKFLOW, ("pg_write", "pg_read")))
        self.assertEqual(workload.PROVIDER_SERVICES[receiver.NAME],
                         (workload.PROVIDERS_WORKFLOW, ("http_call", "slack_post", "page")))
        self.assertEqual(sorted(workload.PROVIDER_SERVICES),
                         sorted([provider_services.PG, receiver.NAME, mysql_pod.NAME,
                                 aws_emulator.NAME]))
        self.assertEqual(workload.PROVIDER_SERVICES[mysql_pod.NAME],
                         (workload.MYSQL_WORKFLOW, workload.MYSQL_TASKS))
        # The fs and DuckDB tasks need no service.
        named = {task for _workflow, tasks in workload.PROVIDER_SERVICES.values() for task in tasks}
        self.assertEqual([task for task, _provider in workload.PROVIDER_TASKS if task not in named],
                         ["fs_write", "fs_read", "duck_write", "duck_read"])

    def test_each_service_is_a_deployment_of_one_pod_that_is_ready_with_what_the_tasks_need(self):
        # The runner scales `deployment/<service>` to zero and back to one,
        # and waits for its rollout: a new pod is ready only when it serves.
        sql = provider_services.setup_sql({"team_a": "a" * 32})
        made = {
            provider_services.PG: provider_services.postgres_manifests(NAMESPACE, "b" * 32, sql),
            receiver.NAME: receiver.manifests(NAMESPACE, "image", "script"),
            mysql_pod.NAME: mysql_pod.manifests(NAMESPACE, "c" * 32, "SELECT 1;\n"),
            aws_emulator.NAME: aws_emulator.manifests(NAMESPACE, "emulator", "relay", "script",
                                                      workload.TENANTS),
        }
        self.assertEqual(sorted(made), sorted(disturb.PROVIDER_SERVICES))
        for service, items in made.items():
            (deployment,) = [item for item in items if item["kind"] == "Deployment"]
            self.assertEqual((deployment["metadata"]["name"], deployment["metadata"]["namespace"]),
                             (service, NAMESPACE))
            self.assertEqual(deployment["spec"]["replicas"], 1, service)
            spec = deployment["spec"]["template"]["spec"]
            self.assertTrue(any("readinessProbe" in container for container in spec["containers"]),
                            service)
            # No volume outlives the pod: what a new pod needs is made again.
            self.assertFalse(any("persistentVolumeClaim" in volume for volume in spec["volumes"]),
                             service)
        # The Postgres pod of the provider tasks: the image runs the setup
        # script of the Secret on a new data folder, before it listens on TCP.
        secret, deployment = made[provider_services.PG][:2]
        self.assertEqual(secret["stringData"][provider_services.PG_INIT_FILE], sql)
        container = deployment["spec"]["template"]["spec"]["containers"][0]
        self.assertIn({"name": "init", "mountPath": "/docker-entrypoint-initdb.d", "readOnly": True},
                      container["volumeMounts"])
        self.assertEqual(container["readinessProbe"]["exec"]["command"],
                         ["pg_isready", "-U", "postgres", "-h", "127.0.0.1"])
        for line in ("CREATE TABLE IF NOT EXISTS provider_marks", "REVOKE CONNECT ON DATABASE sp_team_a"):
            self.assertIn(line, sql)
        # The emulator: its relay makes the bucket of each tenant, and the
        # pod is ready when the emulator has them.
        emulator = made[aws_emulator.NAME]
        self.assertIn(aws_emulator.bucket("team_a"), json.dumps(emulator))
        probes = [container["readinessProbe"]["httpGet"]["port"]
                  for container in emulator[1]["spec"]["template"]["spec"]["containers"]
                  if "readinessProbe" in container]
        self.assertEqual(probes, [aws_emulator.HEALTH_PORT])

    def test_a_task_that_failed_with_no_retry_while_its_service_was_stopped(self):
        data = healthy()
        task_rows(data, "team_a", RECEIVER_STOPPED, "http_call")["attempt"] = 1
        verdicts = judge(data)
        self.assertEqual(verdicts[AWAY].state, engine.BROKEN)
        self.assertIn("while standing-receiver was stopped: http_call failed after 1 attempt(s); "
                      "its retry policy gives 3: POST standing-receiver", verdicts[AWAY].details[0])
        self.assertEqual(verdicts["providers.run_once"].state, engine.HOLDS)

    def test_the_same_failures_with_no_stop_are_breaks(self):
        verdicts = judge(without_stops(healthy()))
        self.assertEqual(verdicts["providers.run_once"].state, engine.BROKEN)
        self.assertIn("4 faults in 14 runs", verdicts["providers.run_once"].evidence)
        self.assertEqual(verdicts[AWAY].state, engine.UNKNOWN)
        self.assertEqual(verdicts[BACK].state, engine.UNKNOWN)

    def test_a_stop_explains_the_tasks_that_need_its_service_only(self):
        # The receiver was stopped, and the run failed at a Postgres task.
        data = without_stops(healthy(), keep=receiver.NAME)
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("2 faults in 14 runs", verdict.evidence)
        self.assertIn(f"{run_id('team_a', PG_STOPPED)}, fire time 2026-11-27T10:30:00Z): ended Failed",
                      verdict.details[0])
        self.assertIn("pg_write (postgres) ended Failed, not Completed", verdict.details[1])

    def test_a_task_after_the_stopped_task_that_ran_and_failed_is_explained(self):
        # CLOACINA-T-1116, standing run 14 (11:35): the task after the stopped
        # one still runs and fails on the context the failed task did not
        # pass on. It is a consequence of the stop.
        data = healthy()
        call = task_rows(data, "team_a", RECEIVER_STOPPED, "http_call")
        nxt = task_rows(data, "team_a", RECEIVER_STOPPED, "fs_write")
        nxt["status"] = "Failed"
        nxt["started_at"] = call["completed_at"]
        nxt["completed_at"] = call["completed_at"]
        nxt["error"] = "context missing required param `contents`"
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)

    def test_a_task_that_failed_before_the_stopped_task_ended_is_a_break(self):
        data = healthy()
        call = task_rows(data, "team_a", RECEIVER_STOPPED, "http_call")
        nxt = task_rows(data, "team_a", RECEIVER_STOPPED, "fs_write")
        early = engine.format_time(engine.parse_time(call["completed_at"]) - 60)
        nxt["status"] = "Failed"
        nxt["started_at"] = early
        nxt["completed_at"] = early
        nxt["error"] = "an unrelated failure"
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("fs_write (fs) ended Failed", " ".join(verdict.details))

    def test_a_retry_that_found_the_service_back_completes_the_run(self):
        data = healthy()
        stop_over(data, receiver.NAME, PLAIN)
        task_rows(data, "team_c", PLAIN, "http_call")["attempt"] = 2
        verdicts = judge(data)
        for rule_id in RULES:
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS,
                             f"{rule_id}: {verdicts[rule_id].details}")
        # The three runs of 12:15, and the runs of 10:30 and 10:40.
        self.assertIn("5 runs were active in them; 2 failed at the stopped service after the "
                      "attempts of the retry policy, 3 completed; 18 tasks of other providers ran "
                      "once each", verdicts[AWAY].evidence)
        # The attempt that found the receiver away made no call: one call
        # for two attempts holds, three calls do not.
        record = calls(data, "team_c", PLAIN, "http")[0]
        data["receiver"]["body"]["records"] += [dict(record, received_at=record["received_at"] + 1),
                                                dict(record, received_at=record["received_at"] + 2)]
        verdict = judge(data)["providers.calls"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("the receiver got 3 http call(s), the server recorded 2 attempt(s)",
                      verdict.details[0])

    def test_a_task_of_another_provider_with_a_second_attempt_in_a_stop(self):
        data = healthy()
        stop_over(data, receiver.NAME, PLAIN)
        task_rows(data, "team_c", PLAIN, "duck_write")["attempt"] = 2
        verdicts = judge(data)
        self.assertEqual(verdicts["providers.run_once"].state, engine.BROKEN)
        self.assertIn("duck_write (duckdb) took 2 attempts with no disturbance",
                      verdicts["providers.run_once"].details[0])
        self.assertEqual(verdicts[AWAY].state, engine.BROKEN)
        self.assertIn("while standing-receiver was stopped: duck_write (duckdb) does not need the "
                      "service and took 2 attempts", verdicts[AWAY].details[0])
        # The Postgres tasks do not need the receiver.
        data = healthy()
        stop_over(data, receiver.NAME, PLAIN)
        task_rows(data, "team_c", PLAIN, "pg_read")["attempt"] = 2
        self.assertEqual(judge(data)["providers.run_once"].state, engine.BROKEN)

    def test_two_rows_for_one_attempt_next_to_a_stop_of_the_postgres_pod(self):
        data = healthy()
        set_result(data, "team_a", PG_AFTER, postgres_starts=2)
        verdict = judge(data)["providers.run_once"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("pg_write wrote 2 rows, the server recorded 1 attempt(s)", verdict.details[0])
        # One row for two attempts: the first attempt found the pod away.
        set_result(data, "team_a", PG_AFTER, postgres_starts=1)
        task_rows(data, "team_a", PG_AFTER, "pg_write")["attempt"] = 2
        self.assertEqual(judge(data)["providers.run_once"].state, engine.HOLDS)

    def test_the_rules_of_a_stop_do_not_read_the_receiver(self):
        data = healthy()
        data["receiver"] = {"error": "URLError: connection refused"}
        verdicts = judge(data)
        self.assertEqual(verdicts[AWAY].state, engine.HOLDS, verdicts[AWAY].evidence)
        self.assertEqual(verdicts[BACK].state, engine.HOLDS, verdicts[BACK].evidence)


class ServiceBackTest(unittest.TestCase):
    def test_the_first_run_after_each_stop_completed(self):
        data = healthy()
        for hhmm in (PG_AFTER, RECEIVER_AFTER):
            self.assertEqual({row["run_status"] for row in task_rows(data, "team_a", hhmm)},
                             {"Completed"})
        # The receiver kept the calls of the first run after its stop.
        self.assertEqual(sorted(record["kind"] for record in calls(data, "team_a", RECEIVER_AFTER)),
                         ["http", "pagerduty", "slack"])
        self.assertEqual(calls(data, "team_a", PG_AFTER), [])

    def test_the_first_run_after_a_stop_failed(self):
        data = healthy()
        for row in task_rows(data, "team_a", RECEIVER_AFTER):
            row["run_status"] = "Failed"
        task_rows(data, "team_a", RECEIVER_AFTER, "slack_post").update(
            status="Failed", attempt=3, error="error sending request: connection reset")
        verdicts = judge(data)
        self.assertEqual(verdicts[BACK].state, engine.BROKEN)
        self.assertIn("1 faults in the first runs after 2 stop(s)", verdicts[BACK].evidence)
        self.assertIn("the first run after standing-receiver was back at 2026-11-27T10:41:45Z: "
                      "ended Failed (slack_post: error sending request", verdicts[BACK].details[0])
        self.assertEqual(verdicts["providers.run_once"].state, engine.BROKEN)

    def test_the_first_run_after_a_stop_read_back_no_row(self):
        data = healthy()
        set_result(data, "team_a", PG_AFTER, postgres_starts=0)
        verdict = judge(data)[BACK]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("after standing-providers-pg was back at 2026-11-27T10:31:45Z", verdict.details[0])
        self.assertIn("pg_read found 0 rows of the run after pg_write", verdict.details[0])

    def test_a_first_run_that_fails_on_purpose_is_not_a_fault(self):
        # The first run that the snapshot holds of team_b is on the fire
        # time of the planned 429 of PagerDuty.
        data = healthy()
        self.assertEqual({row["run_status"] for row in task_rows(data, "team_b", REFUSED)}, {"Failed"})
        first = min(row["run_started_at"]
                    for row in data["tenants"]["team_b"]["db"]["provider_tasks"]["rows"])
        self.assertEqual(first, task_rows(data, "team_b", REFUSED)[0]["run_started_at"])
        self.assertEqual(judge(data)[BACK].state, engine.HOLDS)

    def test_a_first_run_next_to_a_killed_agent_is_not_counted(self):
        data = healthy()
        data["disturbances"].append(kill_window(PG_AFTER))
        verdict = judge(data)[BACK]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("5 first runs", verdict.evidence)
        self.assertIn("1 next to another disturbance not counted", verdict.evidence)

    def test_a_stop_older_than_the_rows_of_the_query_is_not_judged(self):
        data = healthy()
        for entry in stops(data):
            entry.update(start="2026-11-27T09:36:00Z", end="2026-11-27T09:41:45Z",
                         settle_until="2026-11-27T09:51:45Z")
        verdicts = judge(data)
        self.assertEqual(verdicts[AWAY].state, engine.UNKNOWN)
        self.assertIn("in the last 150 minutes", verdicts[BACK].evidence)


class OtherRowsTest(unittest.TestCase):
    def test_a_planned_error_of_the_receiver_is_not_a_failure_for_lack_of_room(self):
        data = healthy()
        rows = data["tenants"]["team_a"]["db"]["capacity_failures"]["rows"]
        mine = [row for row in rows if row["workflow"] == workload.PROVIDERS_WORKFLOW]
        self.assertEqual(len(mine), 4)
        for row in mine:
            self.assertTrue(capacity.planned(row), row)
        # The same 429 of another workflow is not planned.
        self.assertFalse(capacity.planned(dict(mine[0], workflow="standing_rollup")))
        self.assertFalse(capacity.planned({"workflow": workload.PROVIDERS_WORKFLOW,
                                           "error": "no agent could take the task"}))

    def test_a_task_that_found_its_service_stopped_is_not_a_failure_for_lack_of_room(self):
        def verdict(service):
            data = healthy()
            # team_a is full at 11:21 in the recorded snapshot.
            data["tenants"]["team_a"]["db"]["capacity_failures"]["rows"].append(
                {"workflow": workload.PROVIDERS_WORKFLOW, "kind": "task", "at": "2026-11-27T11:21:00",
                 "task": f"team_a::{workload.PROVIDERS_PACKAGE}::{workload.PROVIDERS_WORKFLOW}::http_call",
                 "error": "error sending request: Connection refused"})
            data["disturbances"].append(dict(stops(data, service), id="d-test-full",
                                             start="2026-11-27T11:19:00Z", end="2026-11-27T11:24:45Z",
                                             settle_until="2026-11-27T11:34:45Z"))
            snapshot = engine.Snapshot(data)
            rule = next(rule for rule in rules.load().rules
                        if rule.id == "capacity.no_failure_while_full")
            return rule.judge(snapshot)

        self.assertEqual(verdict(receiver.NAME).state, engine.HOLDS)
        # The task does not need the Postgres pod: its stop explains nothing.
        broken = verdict(provider_services.PG)
        self.assertEqual(broken.state, engine.BROKEN)
        self.assertIn("http_call failed at 2026-11-27T11:21:00Z, while the tenant was full",
                      broken.details[0])

    def test_the_failure_row_leaves_the_planned_refusal_to_this_row(self):
        run = {"id": "9b100000", "tenant": "team_a", "workflow_name": workload.PROVIDERS_WORKFLOW,
               "status": "Failed", "start_epoch": 1.0, "end_epoch": 2.0}
        self.assertIsNone(failure.postgres_run_fault(run))
        self.assertIn("ended Failed",
                      failure.postgres_run_fault(dict(run, workflow_name="standing_rollup")))

    def test_the_description_names_the_workflow_and_its_schedule(self):
        package = next(p for p in workload.PACKAGES if p.name == workload.PROVIDERS_PACKAGE)
        self.assertEqual((package.workflow, package.language, package.kind),
                         (workload.PROVIDERS_WORKFLOW, "python", "workflow"))
        self.assertIn(workload.PROVIDERS_WORKFLOW, workload.scheduled_workflows())
        self.assertEqual(set(workload.PROVIDER_CALLS.values())
                         | {task for pair in workload.PROVIDER_FILE_PAIRS.values() for task in pair},
                         {task for task, _provider in workload.PROVIDER_TASKS} - {"pg_write", "pg_read"})


if __name__ == "__main__":
    unittest.main()
