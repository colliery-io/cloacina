"""The chapter "MySQL" (CLOACINA-T-1395): its rules on the recorded snapshot
and on changed copies of it, the fixture of the MySQL workflow, and the MySQL
pod of the suite. Nothing here reaches a server, a cluster or a MySQL.

The recorded snapshot (`recorded/healthy.json`, source `mysql_tasks`) holds
runs of the MySQL workflow for each tenant. The MySQL pod was stopped from
10:46:00 to 10:51:45: the run of team_a at 10:50 failed at the write task
after three attempts, and its run at 10:55 completed.
"""

from __future__ import annotations

import importlib.util
import json
import os
import re
import sys
import types
import unittest

from suite import disturb, engine, mysql_pod, provider_services, rules, sources, workload
from suite.rules import mysql
from suite.tests.test_providers import (Context, fake_cloaca, kill_window, quiet, stops,
                                        without_stops)

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
ROOT = HERE
for _ in range(5):
    ROOT = os.path.dirname(ROOT)
FIXTURE = os.path.join(ROOT, "examples", "fixtures", workload.MYSQL_PACKAGE)
NAMESPACE = disturb.NAMESPACE

RULES = ("mysql.run_once", "mysql.rows", "mysql.service_away", "mysql.service_back")
RUN_ONCE, ROWS, AWAY, BACK = RULES
# Fire times of the recorded snapshot: a plain run, the run that found the
# MySQL pod stopped, and the first run after the pod was back.
PLAIN, STOPPED, AFTER = "12:10", "10:50", "10:55"
REFUSED = "connection `standing`: Input/output error: Connection refused (os error 111)"


def healthy():
    return sources.read_snapshot(HEALTHY)


def judge(data):
    registry = rules.load()
    snapshot = engine.Snapshot(data)
    return {rule.id: rule.judge(snapshot) for rule in registry.rules if rule.id in RULES}


def run_id(tenant, hhmm):
    return workload.mysql_run_id(tenant, engine.parse_time(f"2026-11-27T{hhmm}:00Z"))


def task_rows(data, tenant, hhmm, task=None):
    """The rows of one run of the recorded snapshot, or the row of one task."""
    rows = [row for row in data["tenants"][tenant]["db"]["mysql_tasks"]["rows"]
            if row["provider_run"] == run_id(tenant, hhmm)]
    if task is None:
        return rows
    return next(row for row in rows if row["task_name"].endswith(f"::{task}"))


def set_result(data, tenant, hhmm, **values):
    for row in task_rows(data, tenant, hhmm):
        row["result"] = dict(row["result"], **values)


def fail_run(data, tenant, hhmm, error=REFUSED):
    """The write task failed for good: the tasks after it did not start, and
    the run has no result."""
    for row in task_rows(data, tenant, hhmm):
        row["run_status"] = "Failed"
        row["result"] = None
        if row["task_name"].endswith(("::my_read", "::collect")):
            row["status"] = "Skipped"
    write = task_rows(data, tenant, hhmm, "my_write")
    write.update(status="Failed", attempt=3, error=error)


# --- the fixture -----------------------------------------------------------------


def load_tasks():
    """The fixture's module with a stand-in for `cloaca`, and what it
    declared in order."""
    made = []
    path = os.path.join(FIXTURE, "workflow", workload.MYSQL_WORKFLOW, "tasks.py")
    saved = sys.modules.get("cloaca")
    sys.modules["cloaca"] = fake_cloaca(made)
    no_bytecode, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec = importlib.util.spec_from_file_location("fixture_standing_mysql", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = no_bytecode
        if saved is None:
            del sys.modules["cloaca"]
        else:
            sys.modules["cloaca"] = saved
    return module, made


class FixtureTest(unittest.TestCase):
    def test_the_fixture_and_the_description_agree(self):
        tasks, made = load_tasks()
        self.assertEqual(tasks.WORKFLOW, workload.MYSQL_WORKFLOW)
        self.assertEqual(tasks.RESULT_KEY, workload.MYSQL_RESULT_KEY)
        self.assertEqual(tasks.RUN_KEY, workload.MYSQL_RUN_KEY)
        self.assertEqual(tasks.run_id("team_a", "2026-11-27T12:10:00+00:00"), run_id("team_a", PLAIN))
        members = [item for item in made if "from_" in item]
        self.assertEqual(tuple(item["id"] for item in members), workload.MYSQL_TASKS)
        self.assertEqual([item["constructor"] for item in members], ["execute", "query"])
        # One chain: each task waits for the task before it.
        steps = [item for item in made if "id" in item]
        self.assertEqual([item["id"] for item in steps], ["prepare", "my_write", "my_read", "collect"])
        self.assertEqual(steps[0]["dependencies"], [])
        for before, item in zip(steps, steps[1:]):
            self.assertEqual(item["dependencies"], [before["id"]], item["id"])
        self.assertEqual([item["trigger"] for item in made if "trigger" in item],
                         [{"on": workload.MYSQL_WORKFLOW, "cron": "*/5 * * * *"}])
        package = next(p for p in workload.PACKAGES if p.name == workload.MYSQL_PACKAGE)
        self.assertEqual(package.workflow, workload.MYSQL_WORKFLOW)
        self.assertIn(workload.MYSQL_WORKFLOW, workload.scheduled_workflows())

    def test_each_member_names_the_version_of_the_provider_and_the_manifest_bundles_it(self):
        _tasks, made = load_tasks()
        with open(os.path.join(FIXTURE, "package.toml"), encoding="utf-8") as handle:
            manifest = handle.read()
        self.assertIn(f'name = "{workload.MYSQL_PACKAGE}"', manifest)
        self.assertIn(f'workflow_name = "{workload.MYSQL_WORKFLOW}"', manifest)
        name = "cloacina-provider-mysql"
        with open(os.path.join(ROOT, "providers", name, "Cargo.toml"), encoding="utf-8") as handle:
            version = re.search(r'^version = "([^"]+)"', handle.read(), re.M).group(1)
        for item in made:
            if "from_" in item:
                self.assertEqual(item["from_"], f"{name}@{version}")
                # A native provider takes no grants.
                self.assertEqual(item["runtime"], "native")
                self.assertNotIn("grants", item)
        self.assertIn(f'{name} = {{ path = "__WORKSPACE__/providers/{name}" }}', manifest)

    def test_the_members_use_the_connection_the_table_and_the_procedure_of_the_bring_up(self):
        tasks, made = load_tasks()
        members = {item["id"]: item for item in made if "from_" in item}
        env = mysql_pod.tenant_env("team_a", NAMESPACE, mysql_pod.credentials())
        prefix = f"MYSQL_{tasks.CONNECTION.upper()}_"
        # The variables the provider reads (its README), each from the bring-up.
        for name in ("HOST", "USER", "PASSWORD", "PORT", "DATABASE", "SSLMODE", "POOL_SIZE"):
            self.assertIn(prefix + name, env)
        self.assertTrue(all(name.startswith(prefix) for name in env))
        for item in members.values():
            self.assertEqual(item["config"]["connection"], tasks.CONNECTION)
        self.assertEqual(members["my_write"]["config"]["sql"], f"CALL {mysql_pod.PROCEDURE}(?, ?)")
        self.assertIn(f"FROM {mysql_pod.TABLE} WHERE run_id = ?", members["my_read"]["config"]["sql"])

    def test_the_python_tasks_give_each_member_its_parameters_and_keep_its_answer(self):
        tasks, made = load_tasks()
        os.environ["CLOACINA_VAR_STANDING_TENANT"] = "team_a"
        self.addCleanup(os.environ.pop, "CLOACINA_VAR_STANDING_TENANT", None)
        run = run_id("team_a", PLAIN)
        context = quiet(tasks.prepare, Context({"scheduled_time": "2026-11-27T12:10:00+00:00"}))
        self.assertEqual(context.get(workload.MYSQL_RUN_KEY), run)
        members = {item["id"]: item for item in made if "from_" in item}
        # Each key a member reads is a key `prepare` writes, with a value for
        # each `?` of the statement.
        self.assertEqual(context.get(members["my_write"]["config"]["params_key"]), [run, "team_a"])
        self.assertEqual(context.get(members["my_read"]["config"]["params_key"]), [run])
        for item in members.values():
            self.assertEqual(item["config"]["sql"].count("?"),
                             len(context.get(item["config"]["params_key"])), item["id"])
        context.values.update(rows=[{"starts": 2}], row_count=1)
        quiet(tasks.collect, context)
        self.assertEqual(context.get(workload.MYSQL_RESULT_KEY), {"run": run, "mysql_starts": 2})

    def test_a_run_by_hand_has_an_id_with_no_fire_time(self):
        tasks, _made = load_tasks()
        self.assertEqual(tasks.run_id("team_a", None, now=1795781400.25), "my.team_a.m1795781400250")


# --- the MySQL pod ---------------------------------------------------------------


class PodTest(unittest.TestCase):
    def test_a_password_that_is_there_is_kept(self):
        first = mysql_pod.credentials()
        self.assertEqual(list(first), [mysql_pod.PASSWORD_VAR])
        self.assertRegex(first[mysql_pod.PASSWORD_VAR], provider_services.CREDENTIAL)
        self.assertEqual(mysql_pod.credentials(first), first)
        self.assertNotEqual(mysql_pod.credentials({mysql_pod.PASSWORD_VAR: "not hex"}),
                            {mysql_pod.PASSWORD_VAR: "not hex"})
        # The variables of the other provider tasks stay as they are.
        self.assertNotIn(mysql_pod.PASSWORD_VAR, provider_services.CREDENTIALS)

    def test_the_tenant_environment_names_the_tenants_own_database(self):
        made = mysql_pod.credentials()
        env = mysql_pod.tenant_env("team_b", NAMESPACE, made)
        self.assertEqual(env["MYSQL_STANDING_HOST"],
                         "standing-mysql.cloacina-bdd-standing.svc.cluster.local")
        self.assertEqual((env["MYSQL_STANDING_USER"], env["MYSQL_STANDING_DATABASE"]),
                         ("sp_team_b", "sp_team_b"))
        self.assertEqual(env["MYSQL_STANDING_PORT"], "3306")
        self.assertEqual(env["MYSQL_STANDING_SSLMODE"], "disable")
        self.assertEqual(env[mysql_pod.PASSWORD_VAR], made[mysql_pod.PASSWORD_VAR])
        with self.assertRaises(ValueError):
            mysql_pod.name("team-b; DROP")

    def test_the_setup_script_makes_a_user_a_database_a_table_and_a_procedure_for_each_tenant(self):
        passwords = {"team_a": "a" * 32, "team_b": "b" * 32}
        sql = mysql_pod.setup_sql(passwords)
        for line in ("CREATE DATABASE IF NOT EXISTS `sp_team_a`;",
                     "CREATE USER IF NOT EXISTS 'sp_team_a'@'%' IDENTIFIED BY 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';",
                     "ALTER USER 'sp_team_b'@'%' IDENTIFIED BY 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';",
                     # A user reads and calls in its own database only.
                     "GRANT SELECT, EXECUTE ON `sp\\_team\\_b`.* TO 'sp_team_b'@'%';",
                     "USE `sp_team_b`;"):
            self.assertIn(line, sql)
        self.assertEqual(sql.count("GRANT "), 2)
        self.assertEqual(sql.count(f"CREATE TABLE IF NOT EXISTS {mysql_pod.TABLE} "), 2)
        self.assertEqual(sql.count("DELIMITER //\nCREATE PROCEDURE IF NOT EXISTS"), 2)
        self.assertEqual(sql.count("END//\nDELIMITER ;"), 2)
        # The procedure writes one row for each call, and gives no error of its own.
        self.assertIn(f"INSERT INTO {mysql_pod.TABLE} (run_id, tenant) VALUES (p_run, p_tenant);",
                      mysql_pod.procedure_sql())
        self.assertNotIn("SIGNAL", sql)
        for bad in ("x'; DROP USER root; --", None, ""):
            with self.assertRaises(ValueError):
                mysql_pod.setup_sql({"team_a": bad})
        # The script goes to the client on stdin: it holds the passwords. The
        # root password comes from the pod's own environment.
        args = mysql_pod.setup_args(NAMESPACE)
        self.assertEqual(args[:5], ["exec", "-i", "-n", NAMESPACE, "deploy/standing-mysql"])
        self.assertEqual(args[-3:], ["sh", "-c", 'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mysql -uroot'])
        self.assertNotIn("a" * 32, " ".join(args))

    def test_the_pod_runs_the_setup_script_on_a_new_data_folder(self):
        # The pod that comes back after `provider_away` is new: the image
        # runs the script of the Secret before the server listens on TCP,
        # and the pod is ready only when it answers there.
        items = mysql_pod.manifests(NAMESPACE, "c" * 32, "SELECT 1;\n")
        self.assertEqual([item["kind"] for item in items], ["Secret", "Deployment", "Service"])
        self.assertEqual(items[0]["stringData"], {"MYSQL_ROOT_PASSWORD": "c" * 32,
                                                 mysql_pod.INIT_FILE: "SELECT 1;\n"})
        spec = items[1]["spec"]["template"]["spec"]
        container = spec["containers"][0]
        mounts = {m["name"]: m["mountPath"] for m in container["volumeMounts"]}
        self.assertEqual(mounts, {"data": "/var/lib/mysql", "init": "/docker-entrypoint-initdb.d"})
        volumes = {v["name"]: v for v in spec["volumes"]}
        self.assertIn("emptyDir", volumes["data"])
        self.assertEqual(items[1]["spec"]["strategy"], {"type": "Recreate"})
        self.assertEqual(container["image"], "mysql:8.4")
        self.assertEqual(container["readinessProbe"]["exec"]["command"][:4],
                         ["mysqladmin", "ping", "-h", "127.0.0.1"])
        self.assertEqual(spec["volumes"][1]["secret"]["secretName"], items[0]["metadata"]["name"])
        env = {e["name"]: e for e in container["env"]}
        self.assertEqual(env["MYSQL_ROOT_HOST"]["value"], "localhost")
        self.assertNotIn("c" * 32, json.dumps(items[1]))
        self.assertEqual(items[2]["spec"]["ports"][0]["port"], mysql_pod.PORT)

    def test_the_agents_of_a_tenant_reach_the_pod(self):
        policy = mysql_pod.agent_egress_policy("team_a", NAMESPACE)
        self.assertEqual(policy["metadata"]["namespace"], workload.agent_namespace("team_a"))
        self.assertNotEqual(policy["metadata"]["name"],
                            provider_services.agent_egress_policy("team_a", NAMESPACE)["metadata"]["name"])
        (rule,) = policy["spec"]["egress"]
        self.assertEqual(rule["to"][0]["podSelector"]["matchLabels"], mysql_pod.LABELS)
        self.assertEqual(rule["to"][0]["namespaceSelector"]["matchLabels"],
                         {"kubernetes.io/metadata.name": NAMESPACE})
        self.assertEqual(rule["ports"], [{"protocol": "TCP", "port": 3306}])


class FakeWorld:
    """The parts of a `StandingWorld` the bring-up of the MySQL pod uses,
    with no cluster: the Secrets it finds, and what it applies and runs."""

    def __init__(self, secrets, returncode=0):
        self.ns = NAMESPACE
        self.tenants = ("team_a", "team_b")
        self.provider_passwords = {}
        self.secrets = secrets
        self.returncode = returncode
        self.applied, self.ran, self.stdin = [], [], []

    def _secret_data(self, name, namespace):
        return dict(self.secrets.get((namespace, name), {}))

    def _apply(self, items, what):
        self.applied.append((what, items))
        for item in items:
            if item["kind"] == "Secret":
                key = (item["metadata"]["namespace"], item["metadata"]["name"])
                self.secrets[key] = dict(item["stringData"])

    def kubectl(self, *args, **_kwargs):
        self.ran.append(args)

    def _kubectl_stdin(self, args, text):
        self.stdin.append((args, text))
        return types.SimpleNamespace(returncode=self.returncode, stderr="ERROR 1064")


class BringUpTest(unittest.TestCase):
    def setUp(self):
        sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(HERE))))
        self.addCleanup(sys.path.pop, 0)
        from bdd.standing_world import StandingWorld
        self.world_class = StandingWorld

    def deploy(self, world):
        with open(os.devnull, "w", encoding="utf-8") as sink:
            saved, sys.stdout = sys.stdout, sink
            try:
                self.world_class.deploy_mysql(world)
            finally:
                sys.stdout = saved

    def env_secret(self, world, tenant):
        return world.secrets[(workload.agent_namespace(tenant), workload.TENANT_ENV_SECRET)]

    def test_the_first_bring_up_makes_the_password_and_a_later_one_keeps_it(self):
        world = FakeWorld({})
        self.assertEqual(self.world_class.ensure_tenant_env(world), ["team_a", "team_b"])
        made = self.env_secret(world, "team_a")
        self.assertEqual(made["MYSQL_STANDING_USER"], "sp_team_a")
        self.assertRegex(made[mysql_pod.PASSWORD_VAR], provider_services.CREDENTIAL)
        self.assertNotEqual(made[mysql_pod.PASSWORD_VAR],
                            self.env_secret(world, "team_b")[mysql_pod.PASSWORD_VAR])
        # The Secret that is there now: no tenant changes, no agent restarts.
        again = FakeWorld(dict(world.secrets))
        self.assertEqual(self.world_class.ensure_tenant_env(again), [])
        self.assertEqual(self.env_secret(again, "team_a"), made)
        # A Secret of an older bring-up, with no variable of MySQL: the
        # other credentials stay, and the agents restart for the new one.
        older = {key: {name: value for name, value in data.items() if not name.startswith("MYSQL_")}
                 for key, data in world.secrets.items()}
        third = FakeWorld(older)
        self.assertEqual(self.world_class.ensure_tenant_env(third), ["team_a", "team_b"])
        self.assertEqual(self.env_secret(third, "team_a")["POSTGRES_STANDING_PASSWORD"],
                         made["POSTGRES_STANDING_PASSWORD"])

    def test_the_pod_gets_the_passwords_of_the_tenants_on_stdin(self):
        world = FakeWorld({})
        self.world_class.ensure_tenant_env(world)
        world.applied.clear()
        self.deploy(world)
        passwords = {tenant: self.env_secret(world, tenant)[mysql_pod.PASSWORD_VAR]
                     for tenant in world.tenants}
        sql = mysql_pod.setup_sql(passwords)
        ((what, items),) = world.applied
        self.assertEqual(what, "the MySQL pod")
        self.assertEqual([item["kind"] for item in items],
                         ["Secret", "Deployment", "Service", "NetworkPolicy", "NetworkPolicy"])
        self.assertEqual(items[0]["stringData"][mysql_pod.INIT_FILE], sql)
        self.assertEqual([item["metadata"]["namespace"] for item in items[3:]],
                         [workload.agent_namespace(tenant) for tenant in world.tenants])
        self.assertEqual([args[:3] for args in world.ran],
                         [("rollout", "status", "deploy/standing-mysql")])
        self.assertEqual(world.stdin, [(mysql_pod.setup_args(NAMESPACE), sql)])
        # No password is an argument of a command.
        for args in world.ran + [world.stdin[0][0]]:
            for password in passwords.values():
                self.assertNotIn(password, " ".join(args))
        # A later bring-up keeps the root password of the pod.
        root = items[0]["stringData"][mysql_pod.ROOT_PASSWORD]
        world.applied.clear()
        self.deploy(world)
        self.assertEqual(world.applied[0][1][0]["stringData"][mysql_pod.ROOT_PASSWORD], root)

    def test_a_setup_script_that_fails_stops_the_bring_up(self):
        world = FakeWorld({}, returncode=1)
        self.world_class.ensure_tenant_env(world)
        with self.assertRaises(AssertionError) as caught:
            self.deploy(world)
        self.assertIn("ERROR 1064", str(caught.exception))

    def test_the_pod_is_not_made_before_the_passwords(self):
        with self.assertRaises(ValueError):
            self.deploy(FakeWorld({}))


# --- the rules -------------------------------------------------------------------


class RunTest(unittest.TestCase):
    def test_a_run_names_itself_from_its_context_or_its_fire_time(self):
        rows = [dict(row) for row in task_rows(healthy(), "team_a", PLAIN)]
        run = mysql.Run("team_a", rows)
        self.assertEqual(run.run, run_id("team_a", PLAIN))
        self.assertEqual((run.attempts("my_write"), run.attempts("my_read")), (1, 1))
        self.assertEqual(run.max_attempts("my_write"), workload.PROVIDER_TASK_ATTEMPTS)
        self.assertEqual(run.count("mysql_starts"), 1)
        for row in rows:
            row["provider_run"], row["result"] = None, None
        bare = mysql.Run("team_a", rows)
        self.assertEqual(bare.run, run_id("team_a", PLAIN))
        self.assertIsNone(bare.count("mysql_starts"))


class HealthyTest(unittest.TestCase):
    def test_each_rule_holds_and_says_what_it_read(self):
        verdicts = judge(healthy())
        for rule_id in RULES:
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS,
                             f"{rule_id}: {verdicts[rule_id].evidence} {verdicts[rule_id].details}")
        self.assertIn("11 runs, each MySQL task once for each attempt; 10 ended completed, "
                      "1 failed while the MySQL pod was stopped", verdicts[RUN_ONCE].evidence)
        self.assertIn("10 completed runs", verdicts[ROWS].evidence)
        self.assertIn("1 stop(s) of standing-mysql: 1 runs were active in them; 1 failed at the "
                      "stopped service after the attempts of the retry policy, 0 completed",
                      verdicts[AWAY].evidence)
        # team_a at 10:55; the first runs the snapshot holds of team_b and team_c.
        self.assertIn("3 first runs after 1 stop(s) of standing-mysql", verdicts[BACK].evidence)

    def test_the_rules_are_in_the_providers_row_and_each_disturbance_tests_the_first(self):
        from suite import promises
        registry = rules.load()
        mine = {rule.id: rule for rule in registry.rules if rule.id in RULES}
        self.assertEqual({rule.promise for rule in mine.values()},
                         {"providers.mysql_run_once", "providers.mysql_rows",
                          "providers.service_away", "providers.service_back"})
        for rule in mine.values():
            self.assertEqual(promises.row_of(rule.promise), "Providers")
            self.assertIn(workload.MYSQL_WORKFLOW, workload.EVIDENCE[rule.promise])
        for kind in ("kill_agent", "restart_server", "postgres_away", "provider_away"):
            self.assertIn("providers.mysql_run_once", promises.DISTURBANCE_TESTS[kind])

    def test_no_run_is_cannot_judge(self):
        data = healthy()
        for tenant in data["tenants"].values():
            tenant["db"]["mysql_tasks"]["rows"] = []
        for verdict in judge(data).values():
            self.assertEqual(verdict.state, engine.UNKNOWN, verdict.evidence)

    def test_a_run_that_just_ended_is_judged_in_a_later_pass(self):
        data = healthy()
        for row in task_rows(data, "team_a", PLAIN):
            row["run_status"] = "Failed"
            row["run_completed_at"] = "2026-11-27T12:19:30.000"
        self.assertEqual(judge(data)[RUN_ONCE].state, engine.HOLDS)


class RunOnceTest(unittest.TestCase):
    def test_a_run_that_failed(self):
        data = healthy()
        fail_run(data, "team_c", PLAIN)
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("2 faults in 11 runs", verdict.evidence)
        self.assertIn("ended Failed, not Completed (my_write: connection `standing`", verdict.details[0])
        self.assertIn("my_write (mysql) ended Failed, not Completed: connection `standing`",
                      verdict.details[1])

    def test_a_second_attempt_with_no_disturbance(self):
        data = healthy()
        task_rows(data, "team_a", PLAIN, "my_read").update(attempt=2, error="lost connection")
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("my_read (mysql) took 2 attempts with no disturbance: lost connection",
                      verdict.details[0])

    def test_a_second_attempt_next_to_a_killed_agent_is_not_a_fault(self):
        data = healthy()
        task_rows(data, "team_a", PLAIN, "my_write")["attempt"] = 2
        set_result(data, "team_a", PLAIN, mysql_starts=2)
        data["disturbances"].append(kill_window(PLAIN))
        verdicts = judge(data)
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS, verdicts[RUN_ONCE].details)
        self.assertEqual(verdicts[ROWS].state, engine.HOLDS, verdicts[ROWS].details)

    def test_a_task_with_no_row(self):
        data = healthy()
        rows = data["tenants"]["team_b"]["db"]["mysql_tasks"]["rows"]
        rows[:] = [row for row in rows if not row["task_name"].endswith("::my_read")]
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("no task my_read", verdict.details[0])


class RowsTest(unittest.TestCase):
    def test_two_rows_for_one_attempt(self):
        data = healthy()
        set_result(data, "team_a", PLAIN, mysql_starts=2)
        verdict = judge(data)[ROWS]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("1 of 10 runs", verdict.evidence)
        self.assertIn("my_write wrote 2 rows, the server recorded 1 attempt(s)", verdict.details[0])

    def test_one_row_for_two_attempts(self):
        data = healthy()
        task_rows(data, "team_b", "11:50", "my_write")["attempt"] = 2
        verdict = judge(data)[ROWS]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("my_write wrote 1 rows, the server recorded 2 attempt(s)", verdict.details[0])

    def test_no_row_after_the_write(self):
        data = healthy()
        set_result(data, "team_c", PLAIN, mysql_starts=0)
        # Also a fault when a disturbance was near: the write task completed.
        data["disturbances"].append(kill_window(PLAIN))
        verdict = judge(data)[ROWS]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("my_read found 0 rows of the run after my_write", verdict.details[0])

    def test_a_run_with_no_count_is_not_counted(self):
        data = healthy()
        for row in task_rows(data, "team_a", PLAIN):
            row["result"] = None
        verdict = judge(data)[ROWS]
        self.assertEqual(verdict.state, engine.HOLDS)
        self.assertIn("9 completed runs", verdict.evidence)


class ServiceAwayTest(unittest.TestCase):
    """The MySQL pod was stopped (the disturbance `provider_away`)."""

    def test_the_run_of_the_stop_failed_after_the_attempts_of_the_retry_policy(self):
        data = healthy()
        write = task_rows(data, "team_a", STOPPED, "my_write")
        self.assertEqual((write["status"], write["attempt"], write["max_attempts"]), ("Failed", 3, 3))
        self.assertEqual(task_rows(data, "team_a", STOPPED, "my_read")["status"], "Skipped")
        self.assertEqual(stops(data, mysql_pod.NAME)["start"], "2026-11-27T10:46:00Z")

    def test_a_task_that_failed_with_no_retry_while_the_pod_was_stopped(self):
        data = healthy()
        task_rows(data, "team_a", STOPPED, "my_write")["attempt"] = 1
        verdicts = judge(data)
        self.assertEqual(verdicts[AWAY].state, engine.BROKEN)
        self.assertIn("while standing-mysql was stopped: my_write failed after 1 attempt(s); its "
                      "retry policy gives 3: connection `standing`", verdicts[AWAY].details[0])
        # The stop explains the failed run: the rule of the runs does not count it again.
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS, verdicts[RUN_ONCE].details)

    def test_a_retry_policy_of_one_attempt_is_a_fault(self):
        data = healthy()
        task_rows(data, "team_a", STOPPED, "my_write").update(attempt=1, max_attempts=1)
        verdict = judge(data)[AWAY]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("its retry policy gives 1", verdict.details[0])

    def test_the_same_failure_with_no_stop_is_a_break(self):
        verdicts = judge(without_stops(healthy()))
        self.assertEqual(verdicts[RUN_ONCE].state, engine.BROKEN)
        self.assertIn("ended Failed, not Completed", verdicts[RUN_ONCE].details[0])
        self.assertEqual(verdicts[AWAY].state, engine.UNKNOWN)
        self.assertEqual(verdicts[BACK].state, engine.UNKNOWN)

    def test_the_stop_of_another_service_does_not_explain_a_failed_run(self):
        data = healthy()
        stops(data, mysql_pod.NAME).update(service="standing-receiver", target="service standing-receiver")
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn(f"{run_id('team_a', STOPPED)}, fire time 2026-11-27T10:50:00Z): ended Failed",
                      verdict.details[0])

    def test_a_failed_run_after_the_pod_was_back_is_a_break(self):
        data = healthy()
        fail_run(data, "team_a", AFTER)
        verdicts = judge(data)
        self.assertEqual(verdicts[RUN_ONCE].state, engine.BROKEN)
        self.assertEqual(verdicts[BACK].state, engine.BROKEN)
        self.assertIn("the first run after standing-mysql was back at 2026-11-27T10:51:45Z: ended "
                      "Failed (my_write: connection `standing`", verdicts[BACK].details[0])

    def test_a_retry_that_found_the_pod_back_completes_the_run(self):
        data = healthy()
        for row in task_rows(data, "team_a", STOPPED):
            row.update(run_status="Completed", status="Completed", fleet_agent_id="agent-a1",
                       result={"run": run_id("team_a", STOPPED), "mysql_starts": 1})
        task_rows(data, "team_a", STOPPED, "my_write")["attempt"] = 2
        verdicts = judge(data)
        for rule_id in RULES:
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS, verdicts[rule_id].details)
        self.assertIn("0 failed at the stopped service after the attempts of the retry policy, "
                      "1 completed", verdicts[AWAY].evidence)
        # Not more rows than attempts, also next to the stop.
        set_result(data, "team_a", STOPPED, mysql_starts=3)
        verdict = judge(data)[ROWS]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("my_write wrote 3 rows, the server recorded 2 attempt(s)", verdict.details[0])

    def test_a_second_attempt_of_the_first_run_after_the_stop_is_not_a_fault(self):
        # The window settles for ten minutes after the pod is back.
        data = healthy()
        task_rows(data, "team_a", AFTER, "my_write")["attempt"] = 2
        verdicts = judge(data)
        for rule_id in RULES:
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS, verdicts[rule_id].details)


class ServiceBackTest(unittest.TestCase):
    def test_the_first_run_after_the_stop_has_not_ended_yet(self):
        data = healthy()
        rows = data["tenants"]["team_a"]["db"]["mysql_tasks"]["rows"]
        rows[:] = task_rows(data, "team_a", STOPPED) + task_rows(data, "team_a", AFTER)
        for row in task_rows(data, "team_a", AFTER):
            row.update(run_status="Running", run_completed_at=None)
        verdict = judge(data)[BACK]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("2 first runs after 1 stop(s) of standing-mysql", verdict.evidence)
        self.assertIn("1 not ended yet", verdict.evidence)

    def test_the_first_run_after_the_stop_read_no_count(self):
        data = healthy()
        for row in task_rows(data, "team_a", AFTER):
            row["result"] = None
        verdict = judge(data)[BACK]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("after standing-mysql was back at 2026-11-27T10:51:45Z", verdict.details[0])
        self.assertIn("the run has no count of its rows", verdict.details[0])

    def test_a_stop_that_is_still_open_is_not_judged(self):
        data = healthy()
        stop = stops(data, mysql_pod.NAME)
        del stop["end"], stop["settle_until"]
        verdicts = judge(data)
        self.assertEqual(verdicts[AWAY].state, engine.UNKNOWN)
        self.assertEqual(verdicts[BACK].state, engine.UNKNOWN)
        # The run that failed in it is explained while the window is open.
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS, verdicts[RUN_ONCE].details)


if __name__ == "__main__":
    unittest.main()
