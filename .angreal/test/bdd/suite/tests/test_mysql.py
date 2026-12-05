"""The chapter "MySQL" (CLOACINA-T-1395): its rules on the recorded snapshot
and on changed copies of it, the fixture of the MySQL workflow, and the MySQL
pod of the suite. Nothing here reaches a server, a cluster or a MySQL.

The recorded snapshot (`recorded/healthy.json`, source `mysql_tasks`) holds
runs of the MySQL workflow for each tenant. The runs of team_a at 11:20 and
11:50 and the run of team_b at 11:50 are on a fire time of the planned
deadlock: their write task has two attempts and two rows.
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
from suite.rules import capacity, mysql
from suite.tests.test_providers import Context, fake_cloaca, kill_window, quiet

HERE = os.path.dirname(os.path.abspath(__file__))
HEALTHY = os.path.join(HERE, "recorded", "healthy.json")
ROOT = HERE
for _ in range(5):
    ROOT = os.path.dirname(ROOT)
FIXTURE = os.path.join(ROOT, "examples", "fixtures", workload.MYSQL_PACKAGE)
NAMESPACE = disturb.NAMESPACE

RULES = ("mysql.run_once", "mysql.rows", "mysql.retry")
RUN_ONCE, ROWS, RETRY = RULES
# The fire times of the recorded snapshot.
PLAIN, PLANNED, PLANNED_TOO = "12:10", "11:50", "11:20"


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


def fail_run(data, tenant, hhmm, error):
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
        context.values.update(rows=[{"starts": 2, "faults": 1}], row_count=1)
        quiet(tasks.collect, context)
        self.assertEqual(context.get(workload.MYSQL_RESULT_KEY),
                         {"run": run, "mysql_starts": 2, "mysql_faults": 1})

    def test_a_run_by_hand_has_an_id_with_no_planned_error(self):
        tasks, _made = load_tasks()
        by_hand = tasks.run_id("team_a", None, now=1795781400.25)
        self.assertEqual(by_hand, "my.team_a.m1795781400250")
        self.assertIsNone(mysql_pod.fire_time(by_hand))
        self.assertFalse(mysql_pod.planned(by_hand))


# --- the MySQL pod ---------------------------------------------------------------


class PlanTest(unittest.TestCase):
    def test_the_planned_error_is_on_minutes_20_and_50(self):
        hour = engine.parse_time("2026-11-27T11:00:00Z")
        planned = [slot * 5 for slot in range(12)
                   if mysql_pod.planned(workload.mysql_run_id("team_a", hour + slot * 300))]
        self.assertEqual(planned, [20, 50])
        self.assertEqual(mysql_pod.fire_time(run_id("team_b", PLANNED)),
                         int(engine.parse_time("2026-11-27T11:50:00Z")))
        for text in (None, "", "another text", "my.team_a.", "my.team_a.12x"):
            self.assertFalse(mysql_pod.planned(text), text)

    def test_the_procedure_decides_with_the_numbers_of_the_plan(self):
        sql = mysql_pod.procedure_sql()
        self.assertIn(f"CREATE PROCEDURE IF NOT EXISTS {mysql_pod.PROCEDURE}(", sql)
        self.assertIn("SUBSTRING_INDEX(p_run, '.', -1)", sql)
        self.assertIn("(CAST(fired AS UNSIGNED) DIV 60) MOD 30 = 20;", sql)
        # Only the first call of a run gets the error.
        self.assertIn("SET planned = planned AND starts = 0;", sql)
        # The row is written and kept before the error.
        insert, commit, signal = (sql.index(text) for text in
                                  (f"INSERT INTO {mysql_pod.TABLE}", "COMMIT;", "SIGNAL SQLSTATE '40001'"))
        self.assertLess(insert, commit)
        self.assertLess(commit, signal)
        self.assertIn("MYSQL_ERRNO = 1213", sql)
        # MySQL allows 128 characters in the text of a SIGNAL.
        self.assertLessEqual(len(mysql_pod.FAULT_TEXT), 128)
        self.assertNotIn("'", mysql_pod.FAULT_TEXT)

    def test_the_capacity_row_reads_the_error_as_planned(self):
        row = {"workflow": workload.MYSQL_WORKFLOW,
               "error": f"connection `standing`: Server error: `ERROR 40001 (1213): {mysql_pod.FAULT_TEXT}'"}
        self.assertTrue(capacity.planned(row))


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
        rows = [dict(row) for row in task_rows(healthy(), "team_a", PLANNED)]
        run = mysql.Run("team_a", rows)
        self.assertEqual(run.run, run_id("team_a", PLANNED))
        self.assertTrue(run.with_fault)
        self.assertEqual((run.attempts("my_write"), run.attempts("my_read")), (2, 1))
        self.assertEqual((run.count("mysql_starts"), run.count("mysql_faults")), (2, 1))
        for row in rows:
            row["provider_run"], row["result"] = None, None
        bare = mysql.Run("team_a", rows)
        self.assertEqual(bare.run, run_id("team_a", PLANNED))
        self.assertIsNone(bare.count("mysql_starts"))
        self.assertFalse(mysql.Run("team_a", task_rows(healthy(), "team_a", PLAIN)).with_fault)


class HealthyTest(unittest.TestCase):
    def test_each_rule_holds_and_says_what_it_read(self):
        verdicts = judge(healthy())
        for rule_id in RULES:
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS,
                             f"{rule_id}: {verdicts[rule_id].evidence} {verdicts[rule_id].details}")
        self.assertIn("9 runs ended completed", verdicts[RUN_ONCE].evidence)
        self.assertIn("9 completed runs", verdicts[ROWS].evidence)
        self.assertIn("3 planned deadlocks", verdicts[RETRY].evidence)

    def test_the_rules_are_in_the_providers_row_and_each_disturbance_tests_the_first(self):
        from suite import promises
        registry = rules.load()
        mine = {rule.id: rule for rule in registry.rules if rule.id in RULES}
        self.assertEqual({rule.promise for rule in mine.values()},
                         {"providers.mysql_run_once", "providers.mysql_rows", "providers.mysql_retry"})
        for rule in mine.values():
            self.assertEqual(promises.row_of(rule.promise), "Providers")
            self.assertEqual(workload.EVIDENCE[rule.promise], [workload.MYSQL_WORKFLOW])
        for kind in ("kill_agent", "restart_server", "postgres_away"):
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

    def test_no_planned_run_yet_is_cannot_judge_for_the_retry_rule(self):
        data = healthy()
        for tenant in data["tenants"].values():
            tenant["db"]["mysql_tasks"]["rows"] = [
                row for row in tenant["db"]["mysql_tasks"]["rows"]
                if not mysql_pod.planned(row["provider_run"])]
        verdicts = judge(data)
        self.assertEqual(verdicts[RETRY].state, engine.UNKNOWN, verdicts[RETRY].evidence)
        self.assertEqual(verdicts[RUN_ONCE].state, engine.HOLDS)
        self.assertEqual(verdicts[ROWS].state, engine.HOLDS)


class RunOnceTest(unittest.TestCase):
    def test_a_run_that_failed(self):
        data = healthy()
        fail_run(data, "team_c", PLAIN, "connection `standing`: Input/output error: Connection refused")
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("2 faults in 9 runs", verdict.evidence)
        self.assertIn("ended Failed, not Completed (my_write: connection `standing`", verdict.details[0])
        self.assertIn("my_write ended Failed: connection `standing`", verdict.details[1])

    def test_a_second_attempt_with_no_disturbance_and_no_planned_error(self):
        data = healthy()
        task_rows(data, "team_a", PLAIN, "my_read").update(attempt=2, error="lost connection")
        verdict = judge(data)[RUN_ONCE]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("my_read took 2 attempts with no disturbance: lost connection", verdict.details[0])

    def test_the_second_attempt_of_the_write_task_after_the_planned_error_is_not_a_fault(self):
        data = healthy()
        self.assertEqual(task_rows(data, "team_a", PLANNED, "my_write")["attempt"], 2)
        self.assertEqual(judge(data)[RUN_ONCE].state, engine.HOLDS)
        # The read task of the same run has no planned error.
        task_rows(data, "team_a", PLANNED, "my_read")["attempt"] = 2
        self.assertEqual(judge(data)[RUN_ONCE].state, engine.BROKEN)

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
        self.assertIn("1 of 9 runs", verdict.evidence)
        self.assertIn("my_write wrote 2 rows, the server recorded 1 attempt(s)", verdict.details[0])

    def test_one_row_for_two_attempts(self):
        data = healthy()
        set_result(data, "team_b", PLANNED, mysql_starts=1)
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
        self.assertIn("8 completed runs", verdict.evidence)


class RetryTest(unittest.TestCase):
    def test_no_second_attempt_after_the_error(self):
        data = healthy()
        fail_run(data, "team_a", PLANNED,
                 f"connection `standing`: Server error: `ERROR 40001 (1213): {mysql_pod.FAULT_TEXT}'")
        task_rows(data, "team_a", PLANNED, "my_write")["attempt"] = 1
        verdict = judge(data)[RETRY]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("1 faults in 3 runs with the planned deadlock", verdict.evidence)
        self.assertIn("the task is Failed after 1 attempt(s)", verdict.details[0])

    def test_three_attempts_for_one_error(self):
        data = healthy()
        task_rows(data, "team_a", PLANNED, "my_write")["attempt"] = 3
        set_result(data, "team_a", PLANNED, mysql_starts=3)
        verdict = judge(data)[RETRY]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertEqual(len(verdict.details), 2)
        self.assertIn("3 attempt(s); one error gives two attempts", verdict.details[0])
        self.assertIn("3 rows", verdict.details[1])

    def test_the_error_on_two_calls_of_one_run(self):
        data = healthy()
        set_result(data, "team_b", PLANNED, mysql_faults=2)
        verdict = judge(data)[RETRY]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("2 calls got the error; only the first call of a run gets it", verdict.details[0])

    def test_one_more_attempt_next_to_a_killed_agent_is_not_a_fault(self):
        data = healthy()
        task_rows(data, "team_a", PLANNED, "my_write")["attempt"] = 3
        set_result(data, "team_a", PLANNED, mysql_starts=3)
        data["disturbances"].append(kill_window(PLANNED))
        verdict = judge(data)[RETRY]
        self.assertEqual(verdict.state, engine.HOLDS, verdict.details)
        self.assertIn("3 planned deadlocks", verdict.evidence)

    def test_a_run_the_database_gave_no_error_is_not_judged(self):
        # A new pod has an empty table, and an older procedure gives no error.
        data = healthy()
        task_rows(data, "team_a", PLANNED, "my_write")["attempt"] = 1
        set_result(data, "team_a", PLANNED, mysql_starts=1, mysql_faults=0)
        verdicts = judge(data)
        self.assertEqual(verdicts[RETRY].state, engine.HOLDS, verdicts[RETRY].details)
        self.assertIn("2 planned deadlocks", verdicts[RETRY].evidence)
        self.assertEqual(verdicts[ROWS].state, engine.HOLDS, verdicts[ROWS].details)

    def test_a_run_that_failed_for_another_reason_is_for_the_run_once_rule(self):
        data = healthy()
        fail_run(data, "team_a", PLANNED, "connection `standing`: Input/output error: Connection refused")
        verdicts = judge(data)
        self.assertEqual(verdicts[RETRY].state, engine.HOLDS, verdicts[RETRY].details)
        self.assertEqual(verdicts[RUN_ONCE].state, engine.BROKEN)


if __name__ == "__main__":
    unittest.main()
