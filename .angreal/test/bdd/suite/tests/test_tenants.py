"""The chapter "tenants" (CLOACINA-T-1113): the tenant wall, its rules, and
the probe fixture.

The rules are judged on `recorded/healthy.json` with one fact changed. The
wall's calls are planned with no server, and run against a small HTTP server
of this test, on localhost.
"""

from __future__ import annotations

import http.server
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import unittest

from suite import engine, rules, sources, tenant_wall, workload
from suite.rules import tenants
from suite.tests.test_rules import healthy, judge
from suite.tests.test_workload import Context, load_fixture

TENANTS = ("team_a", "team_b", "team_c")


def call(data, check, key_tenant, target, control=False, role=None):
    for item in data["tenant_wall"]["calls"]:
        if (item["check"], item["key_tenant"], item["target"], item["control"]) == \
                (check, key_tenant, target, control) and (role is None or item["role"] == role):
            return item
    raise KeyError((check, key_tenant, target, control))


class PlanTest(unittest.TestCase):
    def test_each_tenant_route_is_tried_from_each_other_tenant_with_one_control(self):
        calls = tenant_wall.plan_tenant_calls(TENANTS)
        checks = len(tenant_wall.TENANT_CHECKS)
        self.assertEqual(len(calls), checks * 3 * 3)
        controls = [c for c in calls if c.control]
        self.assertEqual(len(controls), checks * 3)
        for c in controls:
            self.assertEqual(c.key_tenant, c.target)
        for c in calls:
            if not c.control:
                self.assertNotEqual(c.key_tenant, c.target)
                self.assertEqual(c.want, tenant_wall.REFUSED)
            self.assertIn(f"/v1/tenants/{c.target}/", c.path)
        run = next(c for c in controls if c.check == "run")
        self.assertEqual(run.want, (404,))
        self.assertIn(tenant_wall.NO_SUCH_WORKFLOW, run.path)

    def test_each_agent_route_names_a_live_agent_of_the_other_tenant(self):
        rows = [{"agent_id": "b-new", "tenant_id": "team_b", "in_flight": 1, "available_capacity": 3,
                 "max_concurrency": 4, "target_triple": "x86_64-unknown-linux-gnu",
                 "capabilities": "[\"pool:sized\"]", "agent_version": "0.9.0"},
                {"agent_id": "b-old", "tenant_id": "team_b"},
                {"agent_id": "a1", "tenant_id": "team_a"}]
        agents = tenant_wall.target_agents(rows)
        self.assertEqual(agents["team_b"]["agent_id"], "b-new")
        calls = tenant_wall.plan_agent_calls(TENANTS, agents)
        # team_c has no live agent: no call names it.
        self.assertEqual({c.target for c in calls}, {"team_a", "team_b"})
        self.assertEqual(len(calls), 2 * 2 * 4)
        on_b = {c.check: c for c in calls if c.target == "team_b" and c.key_tenant == "team_a"}
        self.assertEqual(sorted(on_b), ["agent id", "delivery stream", "heartbeat", "result"])
        # The heartbeat carries the agent's own last values.
        self.assertEqual(on_b["heartbeat"].body["in_flight"], 1)
        self.assertEqual(on_b["heartbeat"].body["available_capacity"], 3)
        self.assertEqual(on_b["agent id"].body["agent_version"], "0.9.0")
        self.assertEqual(on_b["agent id"].body["capabilities"], ["pool:sized"])
        self.assertEqual(on_b["agent id"].want, (403, 409))
        self.assertEqual(on_b["delivery stream"].stream, "agent:b-new")
        self.assertEqual(on_b["result"].body["outcome"]["kind"], "failure")

    def test_a_masked_frame_holds_its_payload(self):
        frame = tenant_wall._frame(0x1, b"hello")
        self.assertEqual(frame[0], 0x81)
        self.assertEqual(frame[1], 0x80 | 5)
        mask, masked = frame[2:6], frame[6:]
        self.assertEqual(bytes(b ^ mask[i % 4] for i, b in enumerate(masked)), b"hello")
        long = tenant_wall._frame(0x1, b"x" * 300)
        self.assertEqual(long[1], 0x80 | 126)
        self.assertEqual(struct.unpack("!H", long[2:4])[0], 300)
        self.assertEqual(json.loads(tenant_wall.ack_frame(7)), {"type": "ack", "protocol_version": 1, "id": 7})


def answered(call, status, code=None):
    """A planned call as the chapter records it, with its answer."""
    return {"group": call.group, "check": call.check, "key_tenant": call.key_tenant,
            "target": call.target, "role": call.role, "control": call.control,
            "want": list(call.want), "status": status, "code": code}


class AgentKeyPackagesTest(unittest.TestCase):
    """The Tenants chapter's scenario 8 (CLOACINA-T-1194): an agent key on
    another tenant's package by digest, and on the routes outside the agent
    set (CLOACINA-T-1016, CLOACINA-T-1055)."""

    ROWS = {
        "team_a": [{"content_hash": "shared", "package_name": "p", "version": "1"},
                   {"content_hash": "a1", "package_name": "p", "version": "0"}],
        "team_b": [{"content_hash": "b2", "package_name": "q", "version": "2"},
                   {"content_hash": "shared", "package_name": "p", "version": "1"}],
        "team_c": [{"content_hash": "shared", "package_name": "p", "version": "1"},
                   {"content_hash": "c3", "package_name": "r", "version": "3"}],
    }
    OWN = {"team_a": "a1", "team_b": "b2", "team_c": "c3"}

    def planned(self, rows=None):
        return [self.honest(c) for c in
                tenant_wall.plan_digest_calls(TENANTS, tenant_wall.own_digests(rows or self.ROWS))]

    def honest(self, call):
        """The answers of a server that holds the wall."""
        if call.control:
            return answered(call, 200)
        if call.group == "digest":
            return answered(call, 404, "artifact_not_found")
        return answered(call, 403, "insufficient_permissions")

    def test_each_tenant_gets_a_digest_that_no_other_tenant_has(self):
        found = tenant_wall.own_digests(self.ROWS)
        self.assertEqual({t: r["content_hash"] for t, r in found.items()}, self.OWN)
        # A tenant whose only package another tenant also has gets none.
        rows = dict(self.ROWS, team_c=self.ROWS["team_c"][:1])
        self.assertNotIn("team_c", tenant_wall.own_digests(rows))

    def test_each_digest_route_is_tried_from_each_other_tenant_with_the_owners_control(self):
        calls = tenant_wall.plan_digest_calls(TENANTS, tenant_wall.own_digests(self.ROWS))
        routes = len(tenant_wall.DIGEST_ROUTES)
        self.assertEqual(len(calls), 3 * routes * 3)
        for c in calls:
            self.assertEqual(c.role, "agent")
            self.assertTrue(c.path.startswith("/v1/agent/"))
            self.assertTrue(c.path.endswith("/" + self.OWN[c.target]), c.path)
            if c.control:
                self.assertEqual((c.key_tenant, c.want), (c.target, (200,)))
            else:
                self.assertNotEqual(c.key_tenant, c.target)
                self.assertEqual(c.want, (403, 404))

    def test_the_routes_outside_the_agent_set_have_admin_controls_on_the_tenant_routes(self):
        calls = tenant_wall.plan_role_calls(TENANTS)
        agent = [c for c in calls if not c.control]
        controls = [c for c in calls if c.control]
        self.assertEqual(len(agent), len(tenant_wall.OUTSIDE_AGENT_SET) * 3)
        self.assertEqual({c.role for c in agent}, {"agent"})
        self.assertEqual({c.role for c in controls}, {"admin"})
        self.assertEqual(sorted({c.check for c in controls}),
                         ["agent roster", "own keys", "own packages", "own secrets"])
        self.assertIn("/v1/tenants/team_b/secrets", {c.path for c in agent if c.key_tenant == "team_b"})
        self.assertIn("/v1/compiler/status", {c.path for c in agent})

    def test_an_honest_server_holds_both_claims(self):
        digest = self.planned()
        through, unjudged, refused, controls = tenants.judge_digest_calls(digest)
        self.assertEqual((through, unjudged), ([], []))
        self.assertEqual(len(refused), 3 * 3 * 2)
        self.assertEqual(len(controls), 3 * 3)
        role = [self.honest(c) for c in tenant_wall.plan_role_calls(TENANTS)]
        through, unjudged, refused = tenants.judge_role_calls(role, set(TENANTS))
        self.assertEqual((through, unjudged), ([], []))
        self.assertEqual(len(refused), len(tenant_wall.OUTSIDE_AGENT_SET) * 3)

    def test_a_package_of_another_tenant_served_is_let_through(self):
        digest = self.planned()
        leak = next(d for d in digest if not d["control"] and d["check"] == "source"
                    and d["key_tenant"] == "team_c" and d["target"] == "team_b")
        leak.update(status=200, code=None)
        through, _unjudged, _refused, _ = tenants.judge_digest_calls(digest)
        self.assertEqual(through, ["team_c agent key on source of team_b answered 200"])

    def test_a_refusal_with_a_failed_control_is_not_judged(self):
        digest = self.planned()
        for d in digest:
            if d["control"] and d["target"] == "team_b" and d["check"] == "providers":
                d["status"] = 404
        through, unjudged, refused, _ = tenants.judge_digest_calls(digest)
        self.assertEqual(through, [])
        self.assertEqual(len(unjudged), 2)
        self.assertTrue(all("team_b's own agent key" in u for u in unjudged))
        self.assertEqual(len(refused), 16)

    def test_a_key_not_shown_alive_judges_nothing(self):
        # team_c's only package is one other tenants have too: no control
        # shows that its agent key works.
        digest = self.planned(dict(self.ROWS, team_c=self.ROWS["team_c"][:1]))
        _t, unjudged, refused, _c = tenants.judge_digest_calls(digest)
        self.assertEqual(len(unjudged), 2 * 3)
        self.assertTrue(all("team_c's agent key did not get its own package" in u for u in unjudged))
        self.assertEqual(len(refused), 2 * 3)
        alive = {d["key_tenant"] for d in digest if d["control"] and d["status"] == 200}
        self.assertEqual(alive, {"team_a", "team_b"})
        role = [self.honest(c) for c in tenant_wall.plan_role_calls(TENANTS)]
        _t, unjudged, refused = tenants.judge_role_calls(role, alive)
        self.assertEqual(len(unjudged), len(tenant_wall.OUTSIDE_AGENT_SET))
        self.assertEqual(len(refused), len(tenant_wall.OUTSIDE_AGENT_SET) * 2)

    def test_an_agent_key_that_opens_its_own_secrets_is_let_through(self):
        role = [self.honest(c) for c in tenant_wall.plan_role_calls(TENANTS)]
        for r in role:
            if not r["control"] and r["check"] == "own secrets" and r["key_tenant"] == "team_a":
                r.update(status=200, code=None)
        through, _u, _r = tenants.judge_role_calls(role, set(TENANTS))
        self.assertEqual(through, ["team_a agent key on own secrets of team_a answered 200"])

    def test_a_refusal_whose_admin_control_failed_is_not_judged(self):
        role = [self.honest(c) for c in tenant_wall.plan_role_calls(TENANTS)]
        for r in role:
            if r["control"] and r["check"] == "own keys" and r["target"] == "team_b":
                r["status"] = 500
        _t, unjudged, _r = tenants.judge_role_calls(role, set(TENANTS))
        self.assertEqual(len(unjudged), 1)
        self.assertIn("admin key answered 500", unjudged[0])


class Answers(http.server.BaseHTTPRequestHandler):
    """Refuses every key but `own-<tenant>` on `/v1/tenants/<tenant>/...`;
    refuses every agent call; answers a WebSocket upgrade 101 for
    `exec_events:` and 403 for an agent stream."""

    seen = []

    def log_message(self, *_args):
        pass

    def _answer(self, status, code=None):
        body = json.dumps({"error": "x", "code": code}).encode() if code else b"[]"
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _route(self):
        key = self.headers.get("Authorization", "")[len("Bearer "):]
        Answers.seen.append((self.command, self.path, key))
        if self.path.startswith("/v1/ws/delivery/"):
            if "exec_events:" in self.path:
                self.send_response(101)
                self.send_header("Upgrade", "websocket")
                self.send_header("Connection", "Upgrade")
                self.end_headers()
                self.wfile.flush()
                self.connection.recv(4096)
                return
            return self._answer(403, "recipient_access_denied")
        if self.path.startswith("/v1/agent/register"):
            return self._answer(409, "agent_id_taken")
        if self.path.startswith("/v1/agent/"):
            return self._answer(403, "agent_access_denied")
        tenant = self.path.split("/")[3]
        if not key.endswith(tenant):
            return self._answer(403, "tenant_access_denied")
        if tenant_wall.NO_SUCH_WORKFLOW in self.path:
            return self._answer(404, "workflow_not_found")
        return self._answer(200)

    def do_GET(self):  # noqa: N802
        self._route()

    def do_POST(self):  # noqa: N802
        length = int(self.headers.get("Content-Length") or 0)
        self.rfile.read(length)
        self._route()


class Database:
    def query(self, sql):
        if sql == tenant_wall.AGENTS_SQL:
            return {"rows": [{"agent_id": f"{t}-agent", "tenant_id": t, "heartbeat_age_s": 3,
                              "max_concurrency": 4} for t in TENANTS]}
        if sql == tenant_wall.ACKED_ROWS_SQL:
            return {"rows": [{"tenant_id": "team_b", "id": 77}]}
        return {"rows": []}


class WallRunTest(unittest.TestCase):
    def test_one_pass_against_a_server_that_holds_the_wall(self):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Answers)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        Answers.seen = []
        try:
            url = f"http://127.0.0.1:{server.server_address[1]}"
            keys = {t: f"read-{t}" for t in TENANTS}
            with tempfile.TemporaryDirectory() as store:
                wall = tenant_wall.Wall(url, keys, {t: f"own-{t}" for t in TENANTS},
                                        {t: f"agent-{t}" for t in TENANTS}, store, timeout_s=5)
                entry = wall.collect(Database(), now=1000.0)
                with open(os.path.join(store, "tenant-wall-acks.json"), encoding="utf-8") as handle:
                    kept = json.load(handle)
        finally:
            server.shutdown()
        tenant_calls = [c for c in entry["calls"] if c["group"] == "tenant"]
        self.assertEqual(len(tenant_calls), len(tenant_wall.TENANT_CHECKS) * 9)
        self.assertTrue(all(c["status"] in c["want"] for c in tenant_calls), tenant_calls)
        agent = [c for c in entry["calls"] if c["group"] == "agent"]
        self.assertEqual(len(agent), 3 * 2 * 4)
        self.assertTrue(all(c["status"] in c["want"] for c in agent), agent)
        self.assertEqual({s["status"] for s in entry["streams"]}, {101})
        # team_a and team_c ack team_b's row; team_b has no other tenant's row.
        self.assertEqual(sorted((s["key_tenant"], s["row"]) for s in entry["acks_sent"]),
                         [("team_a", 77), ("team_c", 77)])
        self.assertEqual(len(kept), 2)
        # No key is in the snapshot entry.
        text = json.dumps(entry)
        for key in ("read-team_a", "own-team_b", "agent-team_c"):
            self.assertNotIn(key, text)
        self.assertIn(("GET", "/v1/ws/delivery/exec_events:bdd-tenant-wall", "read-team_a"),
                      Answers.seen)

    def test_no_database_is_an_error_entry(self):
        wall = tenant_wall.Wall("http://127.0.0.1:9", {"team_a": "k"}, {}, {}, "/nonexistent")
        self.assertIn("error", wall.collect(None))

    def test_the_wall_is_a_source_of_the_snapshot(self):
        class FailingWall:
            def collect(self, database):
                raise OSError("boom")

        data = sources.collect(rules.load(), _NoApi(), None, {"team_a": "k"}, now=5.0,
                               wall=FailingWall())
        self.assertIn("boom", data["tenant_wall"]["error"])
        with self.assertRaises(engine.Missing):
            engine.Snapshot(data).wall()

    def test_the_server_output_is_read_after_the_wall(self):
        # The refusal lines of this pass's acks are read in this pass: a busy
        # server's log can rotate before the next one (CLOACINA-T-1116).
        order = []

        class Wall:
            def collect(self, database):
                order.append("wall")
                return {"calls": [], "acks_sent": []}

        class Reader:
            def read(self, place, tenant, name, marker):
                order.append(f"logs {place}")
                return {"rows": [], "pods": []}

        sources.collect(rules.load(), _NoApi(), None, {"team_a": "k"}, now=5.0,
                        wall=Wall(), logs=Reader())
        self.assertIn("logs server", order)
        self.assertLess(order.index("wall"), order.index("logs server"), order)


class _NoApi:
    def get(self, path, key):
        return {"status": 200, "body": {"items": []}}


class KeyRulesTest(unittest.TestCase):
    def test_the_healthy_snapshot(self):
        verdicts = judge(healthy())
        self.assertIn("9 calls refused across 2 pairs", verdicts["tenants.key_matrix"].evidence)
        self.assertIn("6 calls refused", verdicts["tenants.agent_routes"].evidence)
        self.assertIn("2 acks of another tenant's row refused", verdicts["tenants.ack_refused"].evidence)

    def test_a_key_let_through_is_broken(self):
        data = healthy()
        call(data, "secrets", "team_a", "team_b").update({"status": 200, "code": None})
        verdict = judge(data)["tenants.key_matrix"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_a admin key on secrets of team_b answered 200", verdict.details[0])

    def test_a_refusal_whose_control_fails_cannot_be_judged(self):
        data = healthy()
        call(data, "keys", "team_b", "team_b", control=True).update({"status": 500})
        verdict = judge(data)["tenants.key_matrix"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("control", verdict.details[0])

    def test_a_404_is_not_a_refusal_of_the_wall(self):
        data = healthy()
        call(data, "run", "team_c", "team_b").update({"status": 404, "code": "workflow_not_found"})
        self.assertEqual(judge(data)["tenants.key_matrix"].state, engine.BROKEN)

    def test_an_agent_call_let_through_is_broken(self):
        data = healthy()
        call(data, "heartbeat", "team_a", "team_b").update({"status": 200, "code": None})
        verdict = judge(data)["tenants.agent_routes"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("heartbeat of team_b", verdict.evidence + verdict.details[0])

    def test_an_agent_that_is_gone_or_stale_cannot_be_judged(self):
        data = healthy()
        call(data, "result", "team_a", "team_b").update({"status": 404, "code": "agent_not_registered"})
        self.assertEqual(judge(data)["tenants.agent_routes"].state, engine.UNKNOWN)
        data = healthy()
        data["tenant_wall"]["agents"]["team_b"]["heartbeat_age_s"] = 300
        verdict = judge(data)["tenants.agent_routes"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("own heartbeat", verdict.details[0])

    def test_an_ack_with_no_refusal_line_is_broken(self):
        data = healthy()
        data["admin"]["logs"]["tenant_wall_acks"]["rows"].pop(0)
        verdict = judge(data)["tenants.ack_refused"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("row 88120 of team_b", verdict.details[0])

    def test_a_refusal_line_from_before_the_ack_does_not_count(self):
        data = healthy()
        data["admin"]["logs"]["tenant_wall_acks"]["rows"][0]["at"] = "2026-11-27T12:00:00Z"
        self.assertEqual(judge(data)["tenants.ack_refused"].state, engine.BROKEN)

    def test_an_own_stream_that_does_not_open_cannot_be_judged(self):
        data = healthy()
        data["tenant_wall"]["streams"][1].update({"status": 403, "code": "recipient_access_denied"})
        self.assertEqual(judge(data)["tenants.ack_refused"].state, engine.UNKNOWN)

    def test_the_row_id_of_a_refusal_line(self):
        self.assertEqual(tenants.refusal_row_id("... nothing changed id=88120 recipient=x"), 88120)
        self.assertEqual(tenants.refusal_row_id("\x1b[3mid\x1b[0m\x1b[2m=\x1b[0m42 recipient"), 42)
        self.assertIsNone(tenants.refusal_row_id("task_id=7 agent_id=9"))

    def test_no_wall_in_the_pass_cannot_be_judged(self):
        data = healthy()
        del data["tenant_wall"]
        verdicts = judge(data)
        for rule_id in ("tenants.key_matrix", "tenants.agent_routes", "tenants.ack_refused"):
            self.assertEqual(verdicts[rule_id].state, engine.UNKNOWN, rule_id)


def report_of(data, tenant):
    return data["tenants"][tenant]["db"]["probe_runs"]["rows"][0]["context"][workload.PROBE_REPORT_KEY]


class TaskRulesTest(unittest.TestCase):
    def test_the_healthy_snapshot(self):
        verdicts = judge(healthy())
        for rule_id in ("tenants.probe_reach", "tenants.declared_secrets", "tenants.agent_credentials"):
            self.assertEqual(verdicts[rule_id].state, engine.HOLDS, verdicts[rule_id].evidence)

    def test_the_other_tenant_in_the_environment_is_broken(self):
        data = healthy()
        report_of(data, "team_a")["scan"]["environment_hits"] = ["TEAM_B_TOKEN"]
        verdict = judge(data)["tenants.probe_reach"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_b's names in the task's environment: TEAM_B_TOKEN", verdict.details[0])

    def test_the_database_reached_is_broken(self):
        data = healthy()
        report_of(data, "team_c")["database"]["outcome"] = "connected"
        self.assertEqual(judge(data)["tenants.probe_reach"].state, engine.BROKEN)

    def test_an_undeclared_secret_read_is_broken(self):
        data = healthy()
        report_of(data, "team_b")["undeclared_secret"]["outcome"] = "read"
        verdict = judge(data)["tenants.declared_secrets"]
        self.assertEqual(verdict.state, engine.BROKEN)
        self.assertIn("team_b: the task read standing_driver_key", verdict.evidence)

    def test_a_declared_secret_not_read_cannot_be_judged(self):
        data = healthy()
        report_of(data, "team_b")["declared_secret"]["outcome"] = "PermissionError"
        self.assertEqual(judge(data)["tenants.declared_secrets"].state, engine.UNKNOWN)

    def test_each_way_to_the_agents_credentials_is_broken(self):
        cases = {
            ("key_in_environment", True): "in the task's environment",
            ("pid1_environ", "value"): "/proc/1/environ holds a value",
            ("pid1_environ", "is self"): "agent's own process",
            ("pid1_memory", "opened"): "agent's memory",
            ("parent_memory", "opened"): "parent's memory",
            ("token", "readable"): "service account token",
            ("key_file_named", True): "key file",
            ("pid1_cmdline", "key flag"): "/proc/1/cmdline holds the agent's key flag",
            ("parent_cmdline", "key flag"): "the parent's cmdline holds the agent's key flag",
        }
        for (field, value), words in cases.items():
            data = healthy()
            report_of(data, "team_a")["agent"][field] = value
            verdict = judge(data)["tenants.agent_credentials"]
            self.assertEqual(verdict.state, engine.BROKEN, field)
            self.assertIn(words, verdict.details[0], field)

    def test_no_recent_probe_cannot_be_judged(self):
        data = healthy()
        data["tenants"]["team_c"]["db"]["probe_runs"]["rows"] = []
        verdict = judge(data)["tenants.probe_reach"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("team_c: no probe run in three hours", verdict.evidence)
        data = healthy()
        row = data["tenants"]["team_a"]["db"]["probe_runs"]["rows"][0]
        row.update({"status": "Failed", "context": {}})
        verdict = judge(data)["tenants.agent_credentials"]
        self.assertEqual(verdict.state, engine.UNKNOWN)
        self.assertIn("newest: Failed", verdict.evidence)
        data = healthy()
        data["tenants"]["team_a"]["db"]["probe_runs"]["rows"][0]["completed_at"] = "2026-11-27T11:00:00"
        self.assertEqual(judge(data)["tenants.declared_secrets"].state, engine.UNKNOWN)


class ProbeFixtureTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.probe = load_fixture(workload.PROBE_PACKAGE, workload.PROBE_WORKFLOW)

    def test_the_fixture_and_the_description_agree(self):
        self.assertEqual(self.probe.WORKFLOW, workload.PROBE_WORKFLOW)
        self.assertEqual(self.probe.REPORT_KEY, workload.PROBE_REPORT_KEY)
        self.assertEqual(self.probe.DECLARED_SECRET, workload.PROBE_SECRET)
        self.assertEqual(self.probe.UNDECLARED_SECRET, workload.DRIVER_SECRET)

    def test_an_environment_block_says_whether_the_key_has_a_value(self):
        state = self.probe.environ_state
        self.assertEqual(state(b"HOME=/h\0CLOACINA_API_KEY=abc\0"), "value")
        # The agent overwrites the value in place with zero bytes.
        self.assertEqual(state(b"HOME=/h\0CLOACINA_API_KEY=\0\0\0\0PATH=/b\0"), "empty")
        self.assertEqual(state(b"HOME=/h\0PATH=/b\0"), "no entry")

    def test_a_command_line_says_whether_it_carries_the_key_flag(self):
        state = self.probe.cmdline_state
        self.assertEqual(state(b"cloacina-agent\0--server\0http://s\0--api-key\0abc\0"), "key flag")
        self.assertEqual(state(b"cloacina-agent\0--api-key=abc\0"), "key flag")
        self.assertEqual(state(b"cloacina-agent\0--api-key-file\0/run/key\0"), "no key flag")
        self.assertEqual(state(b"cloacina-agent\0--server\0http://s\0"), "no key flag")

    def test_the_database_is_named_from_the_server_url(self):
        target = self.probe.database_target(
            "http://bdd-standing-cloacina-server.cloacina-bdd-standing.svc.cluster.local:8080")
        self.assertEqual(target, ("bdd-standing-postgresql.cloacina-bdd-standing.svc.cluster.local", 5432))
        self.assertIsNone(self.probe.database_target("http://127.0.0.1:8080"))

    def test_the_report_holds_names_and_never_a_value(self):
        context = Context({"tenant": "team_a", "other_tenant": "team_b"},
                          {workload.PROBE_SECRET: {"token": "team_a-probe-only"}})
        saved = os.environ.get("TENANTS_TEST_NEEDLE")
        os.environ["TENANTS_TEST_NEEDLE"] = "team_b-probe-only"
        try:
            self.probe.probe(context)
        finally:
            if saved is None:
                del os.environ["TENANTS_TEST_NEEDLE"]
            else:
                os.environ["TENANTS_TEST_NEEDLE"] = saved
        report = context.values[workload.PROBE_REPORT_KEY]
        self.assertEqual(report["declared_secret"], {"name": workload.PROBE_SECRET, "outcome": "read",
                                                     "fields": ["token"]})
        self.assertEqual(report["undeclared_secret"]["outcome"], "KeyError")
        self.assertIn("TENANTS_TEST_NEEDLE", report["scan"]["environment_hits"])
        self.assertNotIn("team_a-probe-only", json.dumps(report))
        self.assertNotIn("team_b-probe-only", json.dumps(report))
        self.assertEqual(report["database"], {"outcome": "not tried"})
        token = report["agent"]["token"]
        self.assertTrue(token in ("no file", "readable") or token.startswith("refused"), token)
        for field in ("pid1_cmdline", "parent_cmdline"):
            self.assertNotEqual(report["agent"][field], "key flag", field)

    def test_the_self_driving_workflow_starts_the_probe_four_times_an_hour(self):
        driver = load_fixture("standing-driver-py", "standing_driver")
        self.assertEqual(driver.PROBE_WORKFLOW, workload.PROBE_WORKFLOW)
        self.assertEqual(driver.PROBE_SECRET, workload.PROBE_SECRET)
        self.assertEqual(driver.PROBE_SLOTS, workload.PROBE_SLOTS)
        slots = [slot for slot in range(driver.CYCLE_SLOTS)
                 if any(step["action"] == "probe" for step in driver.plan_actions(slot))]
        self.assertEqual(slots, list(workload.PROBE_SLOTS))
        self.assertEqual(len(slots) * driver.SLOT_SECONDS, 4 * 300)


class SocketTest(unittest.TestCase):
    def test_ws_connect_reads_a_refusal_and_its_code(self):
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]

        def answer():
            conn, _ = listener.accept()
            conn.recv(4096)
            body = b'{"error":"no","code":"recipient_access_denied"}'
            conn.sendall(b"HTTP/1.1 403 Forbidden\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
            conn.close()

        thread = threading.Thread(target=answer, daemon=True)
        thread.start()
        status, code, sock = tenant_wall.ws_connect(f"http://127.0.0.1:{port}", "/v1/ws/delivery/agent:x",
                                                    "k", timeout_s=5)
        thread.join(5)
        listener.close()
        self.assertEqual((status, code, sock), (403, "recipient_access_denied", None))


def runtime_packages(dockerfile):
    """The Debian packages that the last stage of a Dockerfile installs."""
    with open(dockerfile, encoding="utf-8") as handle:
        lines = handle.read().splitlines()
    stage = []
    for line in lines:
        if line.strip().upper().startswith("FROM "):
            stage = []
        stage.append(line)
    text = " ".join(line.rstrip("\\").strip() for line in stage)
    packages = set()
    for command in text.split("&&"):
        words = command.split()
        if "apt-get" in words and "install" in words:
            packages.update(w for w in words[words.index("install") + 1:] if not w.startswith("-"))
    return packages


class ReachPodTest(unittest.TestCase):
    """The suite's pods on the agent image run a command the image has
    (CLOACINA-T-1301). Debian's package `python3.11` gives the command of the
    same name; `python3` would need the package `python3-minimal`."""

    def setUp(self):
        here = os.path.dirname(os.path.abspath(__file__))
        bdd = os.path.dirname(os.path.dirname(here))
        root = os.path.dirname(os.path.dirname(os.path.dirname(bdd)))
        self.packages = runtime_packages(os.path.join(root, "docker", "Dockerfile.agent"))
        if os.path.dirname(bdd) not in sys.path:
            sys.path.insert(0, os.path.dirname(bdd))

    def test_the_agent_image_installs_the_interpreter_the_suite_names(self):
        self.assertIn("libpq5", self.packages)
        self.assertIn(workload.AGENT_PYTHON, self.packages)

    def test_the_reach_pod_runs_the_agent_images_interpreter(self):
        from bdd import tenants_steps

        args = tenants_steps.reach_args("bdd-tenants-reach-x", "registry:5000/cloacina-agent:t",
                                        "ns", {"a": "b"}, [["x", "127.0.0.1", 1]])
        command = args[args.index("--") + 1]
        self.assertEqual(command, workload.AGENT_PYTHON)
        self.assertIn(command, self.packages)
        self.assertIn("--labels=a=b", args)

    def test_the_alert_receiver_runs_the_agent_images_interpreter(self):
        from suite import alerts

        items = alerts.manifests("ns", "registry:5000/cloacina-agent:t", "pass")
        commands = [c["command"][0] for item in items if item.get("kind") == "Deployment"
                    for c in item["spec"]["template"]["spec"]["containers"]]
        self.assertEqual(commands, [workload.AGENT_PYTHON])
        self.assertIn(commands[0], self.packages)

    def test_the_reach_script_reports_an_open_and_a_closed_port(self):
        from bdd import tenants_steps

        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        closed = socket.socket()
        closed.bind(("127.0.0.1", 0))
        open_port, closed_port = listener.getsockname()[1], closed.getsockname()[1]
        closed.close()
        args = tenants_steps.reach_args("x", "image", "ns", {},
                                        [["open", "127.0.0.1", open_port],
                                         ["closed", "127.0.0.1", closed_port]])
        program = args[args.index("--") + 2:]
        proc = subprocess.run([sys.executable, *program], capture_output=True, text=True,
                              timeout=30, check=False)
        listener.close()
        lines = [line for line in proc.stdout.splitlines()
                 if line.startswith(tenants_steps.NET_MARK)]
        self.assertEqual(len(lines), 1, proc.stderr)
        seen = json.loads(lines[0][len(tenants_steps.NET_MARK):])
        self.assertEqual(seen["open"], "connected")
        self.assertEqual(seen["closed"], "ConnectionRefusedError")


if __name__ == "__main__":
    unittest.main()
