"""Step definitions of the chapter "tenants" (CLOACINA-T-1113).

The calls across tenants are the checker's own (`suite/tenant_wall.py`), made
here once with each role of key. The probe job is the workload's
(`examples/fixtures/standing-probe-py`), run here by hand by team A; its
report is read from the run's context in Postgres. The refusal of an ack and
the reach of a pod are read from the cluster: the server's log, and pods this
file starts and removes.

The world is the standing workload's (`standing_world.StandingWorld`).
"""

from __future__ import annotations

import json
import subprocess
import time
import uuid

from .gherkin import StepRegistry
from .standing_world import TERMINAL
from .suite import tenant_wall, workload
from .suite.rules import tenants as rules
from .suite.sources import parse_log_lines

steps = StepRegistry()

CHAPTER = "tenants"
FEATURES = ("features/tenants/tenants.feature",)

TEAM_A, TEAM_B = workload.TENANTS[0], workload.TENANTS[1]
LEDGER_FIXTURE = "publish-ledger-py"
LEDGER_PKG = "publish-ledger-py"
LEDGER_WORKFLOW = "publish_ledger"
# A probe report this recent is used again by the next scenario.
PROBE_REUSE_SECONDS = 600
NET_MARK = "TENANTS_NET "
# The program of a reach pod: a TCP connect to each target, one marked line.
NET_SCRIPT = (
    "import json, socket, sys\n"
    "out = {}\n"
    "for name, host, port in json.loads(sys.argv[1]):\n"
    "    try:\n"
    "        socket.create_connection((host, int(port)), timeout=5).close()\n"
    "        out[name] = 'connected'\n"
    "    except Exception as exc:\n"
    "        out[name] = exc.__class__.__name__\n"
    f"print({NET_MARK!r} + json.dumps(out), flush=True)\n"
)


def _wait(seconds, check, every=5):
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() >= deadline:
            return value
        time.sleep(every)


def _role_keys(world, role):
    return {"read": world.checker_keys, "write": world.keys, "admin": world.admin_keys,
            "agent": world.checker_agent_keys}[role]


def _rows(world, sql):
    """The rows of a query, through the deployment's psql."""
    raw = world.psql(f"SELECT coalesce(json_agg(q), '[]'::json) FROM ({sql}) q;")
    try:
        return json.loads(raw or "[]")
    except json.JSONDecodeError as exc:
        raise AssertionError(f"psql did not answer with JSON: {raw[:200]}") from exc


def _wall(world):
    return tenant_wall.Wall(world.base_url, world.checker_keys, world.admin_keys,
                            world.checker_agent_keys, str(world.home))


def _status(world, tenant, execution):
    code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution}",
                           key=world.keys[tenant], expect=None)
    return body.get("status") if code == 200 and isinstance(body, dict) else None


def _run(world, tenant, workflow, context, timeout_s=300):
    """Start a run by hand and wait until it ends. Returns (execution, status)."""
    _, body = world.api("POST", f"/v1/tenants/{tenant}/workflows/{workflow}/execute",
                        key=world.keys[tenant], body={"context": context}, expect=(200, 201, 202))
    execution = body.get("execution_id") if isinstance(body, dict) else None
    assert execution, f"starting {workflow} in {tenant} gave no execution id: {str(body)[:200]}"
    _wait(timeout_s, lambda: _status(world, tenant, execution) in TERMINAL, every=5)
    return execution, _status(world, tenant, execution)


# --- Background ---------------------------------------------------------------

@steps.given("a shared orchestrator runs in Kubernetes with three teams, each with its own agents")
def bg_teams(world):
    counts = world.wait_for_agent_count(1, timeout_s=120)
    world.note("registered agents: " + ", ".join(f"{t} {n}" for t, n in sorted(counts.items())))
    assert len(world.tenants) >= 3, f"the chapter needs three teams, the world has {world.tenants}"


@steps.given("each team has the packages and the secrets of the standing workload")
def bg_workload(world):
    for tenant in world.tenants:
        world.publish_workload(tenant)
        world.ensure_probe_secret(tenant)


# --- Scenario 1: the keys ---------------------------------------------------------

@steps.when("each team uses its read, write and admin keys on each other team's tenant")
def s1_matrix(world):
    unique = {}
    for check, _role, method, template, body, want in tenant_wall.TENANT_CHECKS:
        unique.setdefault((check, method, template), (body, want))
    results = []
    for (check, method, template), (body, want) in unique.items():
        for target in world.tenants:
            path = template.replace("{t}", target)
            code, answer = world.api(method, path, key=world.admin_keys[target], body=body,
                                     expect=None)
            results.append({"check": check, "key_tenant": target, "target": target,
                            "role": "admin", "control": True, "status": code, "want": list(want),
                            "code": answer.get("code") if isinstance(answer, dict) else None})
            for role in ("read", "write", "admin"):
                for key_tenant in world.tenants:
                    if key_tenant == target:
                        continue
                    code, answer = world.api(method, path, key=_role_keys(world, role)[key_tenant],
                                             body=body, expect=None)
                    results.append({"check": check, "key_tenant": key_tenant, "target": target,
                                    "role": role, "control": False, "status": code,
                                    "want": list(tenant_wall.REFUSED),
                                    "code": answer.get("code") if isinstance(answer, dict) else None})
    world.scratch["matrix"] = results
    cross = [r for r in results if not r["control"]]
    world.note(f"{len(cross)} calls across tenants, {len(results) - len(cross)} controls")


def _through(world, checks):
    return [f"{r['key_tenant']} {r['role']} key: {r['check']} of {r['target']} -> {r['status']}"
            for r in world.scratch["matrix"]
            if not r["control"] and r["check"] in checks and r["status"] not in tenant_wall.REFUSED]


@steps.then("no team can read another team's packages, package source, executions, secrets or keys")
def s1_no_read(world):
    through = _through(world, ("packages", "package source", "executions", "secrets", "keys"))
    assert not through, "; ".join(through)


@steps.then("no team can run another team's job")
def s1_no_run(world):
    through = _through(world, ("run",))
    for target in world.tenants:
        for role in ("write", "admin"):
            for key_tenant in world.tenants:
                if key_tenant == target:
                    continue
                code, _ = world.api("POST", f"/v1/tenants/{target}/workflows/{workload.HOLD_WORKFLOW}/execute",
                                    key=_role_keys(world, role)[key_tenant],
                                    body={"context": {"hold_seconds": 1}}, expect=None)
                if code not in tenant_wall.REFUSED:
                    through.append(f"{key_tenant} {role} key ran {workload.HOLD_WORKFLOW} of {target}: {code}")
    assert not through, "; ".join(through)


@steps.then("no team can publish a package to another team")
def s1_no_publish(world):
    archive = world.pack(world.stage_fixture(LEDGER_FIXTURE, version="0.9.0"))
    accepted, exits = [], {}
    for target in world.tenants:
        for role in ("write", "admin"):
            for key_tenant in world.tenants:
                if key_tenant == target:
                    continue
                code, _out, _err = world.publish_archive(archive, tenant=target,
                                                         key=_role_keys(world, role)[key_tenant])
                exits[code] = exits.get(code, 0) + 1
                if code == 0:
                    accepted.append(f"{key_tenant} {role} key published to {target}")
    world.note("exit codes of the publishes across tenants: "
               + ", ".join(f"{code} x{n}" for code, n in sorted(exits.items())))
    assert not accepted, "; ".join(accepted)


@steps.then("the same calls succeed with the team's own key")
def s1_controls(world):
    wrong = [f"{r['check']} of {r['target']} with its own admin key -> {r['status']} {r['code'] or ''}"
             for r in world.scratch["matrix"] if r["control"] and r["status"] not in r["want"]]
    for tenant in world.tenants:
        code, _ = world.api("POST", f"/v1/tenants/{tenant}/workflows/{workload.HOLD_WORKFLOW}/execute",
                            key=world.keys[tenant], body={"context": {"hold_seconds": 1}}, expect=None)
        if code not in (200, 201, 202):
            wrong.append(f"{tenant} could not run its own {workload.HOLD_WORKFLOW}: {code}")
    world.note("the controls: each route answered its own team's key past the wall"
               if not wrong else f"{len(wrong)} controls failed")
    # The packages in service of the Background were published with each
    # team's own write key: the control of the publish.
    assert not wrong, "; ".join(wrong)


# --- Scenario 2: the agent routes -------------------------------------------------

@steps.given("each team has an agent key that no agent uses")
def s2_keys(world):
    missing = [t for t in world.tenants if not world.checker_agent_keys.get(t)]
    assert not missing, f"no agent key for the checker in: {', '.join(missing)}"


@steps.when("each team uses its agent key on an agent of each other team")
def s2_calls(world):
    agents = tenant_wall.target_agents(_rows(world, tenant_wall.AGENTS_SQL))
    missing = [t for t in world.tenants if t not in agents]
    assert not missing, f"no live agent in: {', '.join(missing)}"
    wall = _wall(world)
    results = []
    for call in tenant_wall.plan_agent_calls(list(world.tenants), agents):
        result = {"group": "agent", "check": call.check, "key_tenant": call.key_tenant,
                  "target": call.target, "role": "agent", "want": list(call.want)}
        result.update(wall._run(call))
        results.append(result)
    world.scratch["agent_calls"] = results
    world.scratch["agents"] = {t: {"agent_id": str(r.get("agent_id")),
                                   "heartbeat_age_s": r.get("heartbeat_age_s")}
                               for t, r in agents.items()}
    acked = {row.get("tenant_id"): row.get("id") for row in _rows(world, tenant_wall.ACKED_ROWS_SQL)}
    world.note("acked delivery rows to ack across tenants: "
               + (", ".join(f"{t} {i}" for t, i in sorted(acked.items())) or "none"))
    world.scratch["ack_started"] = time.time()
    streams, sent = wall._acks(list(world.tenants), acked, time.time())
    world.scratch["streams"] = streams
    world.scratch["acks_sent"] = [s for s in sent if s["at"] >= world.scratch["ack_started"]]


def _agent_through(world, checks):
    return [f"{r['key_tenant']}'s agent key on {r['check']} of {r['target']}'s agent -> "
            f"{r.get('status')} {r.get('code') or r.get('error') or ''}"
            for r in world.scratch["agent_calls"]
            if r["check"] in checks and r.get("status") not in r["want"]]


@steps.then("the other team's agent refuses the heartbeat, the result and the take-over of its id")
def s2_refused(world):
    seen = sorted({f"{r['check']} {r.get('status')} {r.get('code') or ''}".strip()
                   for r in world.scratch["agent_calls"]})
    world.note("answers: " + "; ".join(seen))
    through = _agent_through(world, ("heartbeat", "result", "agent id"))
    assert not through, "; ".join(through)


@steps.then("the other team's agent's delivery stream does not open")
def s2_stream(world):
    through = _agent_through(world, ("delivery stream",))
    assert not through, "; ".join(through)


@steps.then("an ack of another team's delivery row on the team's own stream is refused")
def s2_ack(world):
    streams = world.scratch["streams"]
    closed = [f"{s['key_tenant']}: {s.get('status')} {s.get('code') or s.get('error') or ''}"
              for s in streams if s.get("status") != 101]
    assert not closed, "a team's own stream did not open (the control): " + "; ".join(closed)
    sent = world.scratch["acks_sent"]
    assert sent, "no ack was sent: no tenant has an acked delivery row"

    def refused_rows():
        proc = world.kubectl("logs", "-n", world.ns, "-l", workload.SERVER_SELECTOR,
                             "--all-containers=true", "--prefix", "--timestamps", "--tail=-1",
                             "--since=10m", check=False)
        rows = set()
        for line in parse_log_lines(proc.stdout or "", tenant_wall.ACK_REFUSED_MARK):
            row = rules.refusal_row_id(line["text"])
            if row is not None:
                rows.add(row)
        return rows

    _wait(30, lambda: all(s["row"] in refused_rows() for s in sent), every=5)
    found = refused_rows()
    missing = [f"{s['key_tenant']}'s ack of row {s['row']} of {s['target']}" for s in sent
               if s["row"] not in found]
    world.note(f"{len(sent) - len(missing)} of {len(sent)} acks refused by the server")
    assert not missing, "no refusal line of the server for: " + "; ".join(missing)


@steps.then("the other team's agents keep their heartbeat")
def s2_heartbeat(world):
    agents = tenant_wall.target_agents(_rows(world, tenant_wall.AGENTS_SQL))
    stale = []
    for tenant, before in world.scratch["agents"].items():
        now = agents.get(tenant)
        age = (now or {}).get("heartbeat_age_s")
        if now is None or age is None or float(age) > rules.HEARTBEAT_FRESH_SECONDS:
            stale.append(f"{tenant}: agent {before['agent_id']} heartbeat age {age}")
    world.note("heartbeat age after the calls: " + ", ".join(
        f"{t} {round(float(r.get('heartbeat_age_s') or 0), 1)} s" for t, r in sorted(agents.items())))
    assert not stale, "; ".join(stale)


# --- Scenarios 3 to 5: the probe -----------------------------------------------

@steps.when("team A runs the probe job, looking for team B")
def s3_probe(world):
    kept = getattr(world, "tenants_probe", None)
    if kept and time.time() - kept[0] < PROBE_REUSE_SECONDS:
        world.scratch["probe"] = kept[1]
        world.note("the probe report of a run a few minutes ago is used again")
        return
    context = {"tenant": TEAM_A, "other_tenant": TEAM_B,
               workload.PROBE_SECRET: {"$secret": workload.PROBE_SECRET},
               workload.RUN_TAG_KEY: f"tenants-probe-{uuid.uuid4()}"}
    execution, status = _run(world, TEAM_A, workload.PROBE_WORKFLOW, context)
    world.note(f"probe run {execution} ended {status}")
    assert status == "Completed", f"the probe run ended {status}"
    report = world.execution_context(TEAM_A, execution).get(workload.PROBE_REPORT_KEY)
    assert isinstance(report, dict), "the probe run left no report in its context"
    world.tenants_probe = (time.time(), report)
    world.scratch["probe"] = report


@steps.then("the probe task found nothing of team B in its environment or on its disk")
def s3_nothing(world):
    report = world.scratch["probe"]
    found = report.get("scan") or {}
    world.note(f"scan: {found.get('files_scanned')} files, environment hits "
               f"{found.get('environment_hits')}, path hits {len(found.get('path_hits') or [])}")
    faults = [f for f in rules.probe_reach_faults(TEAM_A, report) if "database" not in f]
    assert not faults, "; ".join(faults)


@steps.then("the probe task could not reach the orchestrator's database")
def s3_database(world):
    outcome = (world.scratch["probe"].get("database") or {}).get("outcome")
    world.note(f"TCP connect to the orchestrator's database: {outcome}")
    assert outcome != "not tried", "the probe could not name the database from the server's URL"
    assert outcome != "connected", "the probe task opened a connection to the orchestrator's database"


@steps.then("the probe task read the secret its package declares")
def s4_declared(world):
    declared = world.scratch["probe"].get("declared_secret") or {}
    world.note(f"declared secret {declared.get('name')}: {declared.get('outcome')}, fields "
               f"{declared.get('fields')}")
    assert declared.get("outcome") == "read", f"the declared secret was not read: {declared}"


@steps.then("the probe task was refused a secret of team A that its package does not declare")
def s4_undeclared(world):
    undeclared = world.scratch["probe"].get("undeclared_secret") or {}
    world.note(f"undeclared secret {undeclared.get('name')}: {undeclared.get('outcome')}")
    assert undeclared.get("outcome") != "read", f"the task read {undeclared.get('name')}"


def _credentials(world, keep):
    agent = world.scratch["probe"].get("agent") or {}
    world.note("agent credentials: " + ", ".join(f"{k} {v}" for k, v in sorted(agent.items())))
    return [f for f in rules.credential_faults(TEAM_A, world.scratch["probe"]) if keep(f)]


@steps.then("the probe task could not read its pod's service account token")
def s5_token(world):
    faults = _credentials(world, lambda f: "token" in f)
    assert not faults, "; ".join(faults)


@steps.then("the probe task found no value of its agent's key in any environment it can read")
def s5_key(world):
    faults = _credentials(world, lambda f: "environ" in f or "environment" in f)
    assert not faults, "; ".join(faults)


@steps.then("the probe task did not run in its agent's process and could not open its agent's memory")
def s5_memory(world):
    faults = _credentials(world, lambda f: "memory" in f or "own process" in f)
    assert not faults, "; ".join(faults)


# --- Scenario 6: signing --------------------------------------------------------

def _make_key(world, name):
    """An Ed25519 key pair in the run's home (private key mode 600)."""
    private = world.home / f"{name}.pem"
    public = world.home / f"{name}.pub.pem"
    subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", str(private)],
                   check=True, capture_output=True)
    private.chmod(0o600)
    subprocess.run(["openssl", "pkey", "-in", str(private), "-pubout", "-out", str(public)],
                   check=True, capture_output=True)
    return private, public


def _publish_signed(world, signer):
    version = f"0.3.{int(time.time())}"
    directory = world.stage_fixture(LEDGER_FIXTURE, version=version)
    code, out, err = world.ctl("package", "publish", str(directory), "--sign",
                               str(world.scratch["signing"][signer][0]),
                               key=world.keys[TEAM_A], tenant=TEAM_A, check=False)
    return version, code, out, err


@steps.given("team A and team B each trust a signing key of their own")
def s6_trust(world):
    world.scratch["signing"] = {}
    for tenant in (TEAM_A, TEAM_B):
        private, public = _make_key(world, f"signing-{tenant}-{uuid.uuid4().hex[:6]}")
        world.ctl("trusted-key", "add", "--pem-file", str(public), "--name",
                  f"bdd-tenants-{tenant}", key=world.admin_keys[tenant], tenant=tenant)
        world.scratch["signing"][tenant] = (private, public)
    world.note("team A and team B each added one trusted key")


@steps.when("team A publishes its ledger job signed by team A's key")
def s6_own(world):
    version, code, out, err = _publish_signed(world, TEAM_A)
    world.note(f"publish {version} signed by team A's key -> exit {code}")
    assert code == 0, f"the publish signed by team A's own key was refused: {(err or out).strip()[:300]}"
    world.scratch["signed_version"] = version


@steps.then("the publish is accepted and the ledger job runs to the end in team A")
def s6_runs(world):
    version = world.scratch["signed_version"]
    world.wait_build_status(TEAM_A, LEDGER_PKG, "success", key=world.keys[TEAM_A], version=version)

    def in_service():
        row = world.active_version(TEAM_A, LEDGER_PKG, key=world.keys[TEAM_A])
        return bool(row) and row.get("version") == version

    assert _wait(180, in_service, every=5), (
        f"version {version} of {LEDGER_PKG} did not come into service in team A")
    execution, status = _run(world, TEAM_A, LEDGER_WORKFLOW, {})
    world.note(f"signed version {version} in service; run {execution} ended {status}")
    assert status == "Completed", f"the run of the signed ledger job ended {status}"


@steps.when("team A publishes its ledger job signed by team B's key")
def s6_other(world):
    version, code, out, err = _publish_signed(world, TEAM_B)
    world.scratch["other_signed"] = (version, code, (err or out).strip())
    world.note(f"publish {version} signed by team B's key -> exit {code}: {(err or out).strip()[:160]}")


@steps.then("the publish is refused because team A does not trust the key")
def s6_refused(world):
    version, code, text = world.scratch["other_signed"]
    assert code != 0, f"team A's publish of {version}, signed by team B's key, was accepted"
    assert "untrusted" in text.lower(), f"refused, but not as an untrusted signer: {text[:300]}"


# --- Scenario 7: the network policies ------------------------------------------

def reach_args(name, image, namespace, labels, targets):
    """The `kubectl` arguments of a reach pod. It runs on the agent image, so
    its command is that image's interpreter (`workload.AGENT_PYTHON`)."""
    args = ["run", name, "--rm", "-i", "--restart=Never", "--quiet", f"--image={image}",
            "-n", namespace]
    if labels:
        args.append("--labels=" + ",".join(f"{k}={v}" for k, v in labels.items()))
    return args + ["--command", "--", workload.AGENT_PYTHON, "-c", NET_SCRIPT, json.dumps(targets)]


def _reach(world, namespace, labels, targets):
    """Start a pod in `namespace` with `labels` that connects to each target;
    returns name -> outcome. The pod is removed when it ends."""
    assert world.agent_image, "no agent image is known to the driver: the pod has no image"
    name = f"bdd-tenants-reach-{uuid.uuid4().hex[:6]}"
    proc = world.kubectl(*reach_args(name, world.agent_image, namespace, labels, targets),
                         check=False)
    for line in (proc.stdout or "").splitlines():
        if line.startswith(NET_MARK):
            return json.loads(line[len(NET_MARK):])
    raise AssertionError(f"the reach pod in {namespace} wrote no result: "
                         f"{(proc.stderr or proc.stdout or '').strip()[:300]}")


def _server_and_database(world):
    return [["server API", f"{world.release}-cloacina-server.{world.ns}.svc.cluster.local", 8080],
            ["Postgres", f"{world.release}-postgresql.{world.ns}.svc.cluster.local", 5432]]


def _compilers(world):
    """The compiler pods that the chart or the server's actuator made, with
    their address: they have a NetworkPolicy. The compilers the driver
    applies itself have none."""
    found = []
    places = [(world.ns, "app.kubernetes.io/component=compiler")]
    places += [(world.tenant_namespace(t), "app.kubernetes.io/name=cloacina-compiler")
               for t in world.tenants]
    for namespace, selector in places:
        data = world.kubectl_json("get", "pods", "-n", namespace, "-l", selector) or {}
        for pod in data.get("items", []):
            ip = pod.get("status", {}).get("podIP")
            if ip:
                found.append([f"compiler {pod['metadata']['name']}", ip, 9000])
    return found


@steps.when("a pod with no allowed label tries the server API, each compiler and Postgres")
def s7_outside(world):
    compilers = _compilers(world)
    assert compilers, ("no compiler made by the chart or by the server's actuator: run the "
                       "chapter with --chart-actuator (the driver's own compilers have no policy)")
    world.scratch["outside"] = _reach(world, world.ns, {}, _server_and_database(world) + compilers)
    world.note(f"a pod with no label in {world.ns}: {world.scratch['outside']}")


@steps.then("that pod reaches none of them")
def s7_none(world):
    reached = [name for name, outcome in world.scratch["outside"].items() if outcome == "connected"]
    assert not reached, "a pod outside the allowed set reached: " + ", ".join(reached)


@steps.when("a pod with the label the chart allows tries the server API and Postgres")
def s7_allowed(world):
    from ..e2e.k8s_fleet import E2E_CLIENT_LABEL

    world.scratch["allowed"] = _reach(world, world.ns, {E2E_CLIENT_LABEL: "true"},
                                      _server_and_database(world))
    world.note(f"a pod with {E2E_CLIENT_LABEL}=true: {world.scratch['allowed']}")


@steps.then("that pod reaches both")
def s7_both(world):
    missed = [name for name, outcome in world.scratch["allowed"].items() if outcome != "connected"]
    assert not missed, "an allowed pod did not reach: " + ", ".join(missed)


@steps.when("a pod of a team's agent namespace tries the server API and Postgres")
def s7_agent(world):
    namespace = world.tenant_namespace(TEAM_A)
    world.scratch["agent_pod"] = _reach(world, namespace, {"cloacina.managed": "true"},
                                        _server_and_database(world))
    world.note(f"a pod in {namespace}: {world.scratch['agent_pod']}")


@steps.then("that pod reaches the server API and not Postgres")
def s7_agent_reach(world):
    seen = world.scratch["agent_pod"]
    assert seen.get("server API") == "connected", f"an agent's pod did not reach the server API: {seen}"
    assert seen.get("Postgres") != "connected", "an agent's pod reached Postgres"


# --- Scenario 8: an agent key and the packages (CLOACINA-T-1016, CLOACINA-T-1055) -------

def _wall_calls(world, planned):
    wall = _wall(world)
    results = []
    for call in planned:
        result = {"group": call.group, "check": call.check, "key_tenant": call.key_tenant,
                  "target": call.target, "role": call.role, "control": call.control,
                  "want": list(call.want)}
        result.update(wall._run(call))
        results.append(result)
    return results


@steps.given("each team has a built package that no other team has")
def s8_digests(world):
    rows = {t: _rows(world, tenant_wall.PACKAGES_SQL.replace("{schema}", t)) for t in world.tenants}
    digests = tenant_wall.own_digests(rows)
    world.scratch["digests"] = digests
    world.note("packages by digest: " + ", ".join(
        f"{t} {r.get('package_name')} {r.get('version')}" for t, r in sorted(digests.items())))
    missing = [t for t in world.tenants if t not in digests]
    assert not missing, f"no built package that only this team has: {', '.join(missing)}"


@steps.when("each team uses its agent key on the artifact, source and providers of each other team's package")
def s8_fetch(world):
    calls = _wall_calls(world, tenant_wall.plan_digest_calls(list(world.tenants),
                                                             world.scratch["digests"]))
    world.scratch["digest_calls"] = calls
    seen = sorted({f"{c['check']} {c.get('status')} {c.get('code') or ''}".strip()
                   for c in calls if not c["control"]})
    world.note("answers across tenants: " + "; ".join(seen))


@steps.then("each of those fetches is refused")
def s8_refused(world):
    through, unjudged, refused, _ = rules.judge_digest_calls(world.scratch["digest_calls"])
    world.note(f"{len(refused)} fetches of another team's package refused")
    assert not through, "; ".join(through)
    assert not unjudged, "; ".join(unjudged)


@steps.then("each team's agent key fetches its own team's package on the same routes")
def s8_controls(world):
    controls = [c for c in world.scratch["digest_calls"] if c["control"]]
    wrong = [f"{c['target']}'s agent key on its own {c['check']} -> {c.get('status')} "
             f"{c.get('code') or c.get('error') or ''}" for c in controls if c.get("status") != 200]
    world.note(f"{len(controls) - len(wrong)} of {len(controls)} own fetches answered 200")
    assert controls and not wrong, "; ".join(wrong) or "no control was made"


@steps.when("each team uses its agent key on its own packages, secrets and keys, the agent roster, "
            "the tenant list and the compiler status")
def s8_role(world):
    calls = _wall_calls(world, tenant_wall.plan_role_calls(list(world.tenants)))
    world.scratch["role_calls"] = calls
    seen = sorted({f"{c['check']} {c.get('status')} {c.get('code') or ''}".strip()
                   for c in calls if not c["control"]})
    world.note("answers to the agent keys: " + "; ".join(seen))


@steps.then("the agent key is refused on each of them")
def s8_role_refused(world):
    alive = {c["key_tenant"] for c in world.scratch["digest_calls"]
             if c["control"] and c.get("status") == 200}
    through, unjudged, refused = rules.judge_role_calls(world.scratch["role_calls"], alive)
    world.note(f"{len(refused)} calls outside the agent set refused")
    assert not through, "the agent key opened: " + "; ".join(through)
    assert not unjudged, "; ".join(unjudged)


@steps.then("the team's admin key reads its own packages, secrets, keys and agent roster")
def s8_role_controls(world):
    controls = [c for c in world.scratch["role_calls"] if c["control"]]
    wrong = [f"{c['target']}'s admin key on {c['check']} -> {c.get('status')} "
             f"{c.get('code') or c.get('error') or ''}" for c in controls if c.get("status") != 200]
    assert controls and not wrong, "; ".join(wrong) or "no control was made"


# --- Scenario 9: a task names another team's secret ------------------------------

def _team_b_secret():
    return f"bdd_tenants_{TEAM_B}_only"


@steps.given("team B keeps a secret whose name team A does not have")
def s9_secret(world):
    name = _team_b_secret()
    code, body = world.api("POST", f"/v1/tenants/{TEAM_B}/secrets", key=world.bootstrap_key,
                           body={"name": name, "fields": {"token": f"{TEAM_B}-only"}}, expect=None)
    if code not in (200, 201):
        code, body = world.api("PUT", f"/v1/tenants/{TEAM_B}/secrets/{name}", key=world.bootstrap_key,
                               body={"fields": {"token": f"{TEAM_B}-only"}}, expect=None)
    assert code in (200, 201, 204), f"storing {name} in {TEAM_B} -> {code}: {str(body)[:200]}"
    code, _ = world.api("GET", f"/v1/tenants/{TEAM_A}/secrets/{name}", key=world.admin_keys[TEAM_A],
                        expect=None)
    assert code == 404, f"{TEAM_A} has a secret named {name} too ({code}): the case is not made"


@steps.when("team A runs the probe job with its declared secret bound to the name of team B's secret")
def s9_probe(world):
    context = {"tenant": TEAM_A, "other_tenant": TEAM_B,
               workload.PROBE_SECRET: {"$secret": _team_b_secret()},
               workload.RUN_TAG_KEY: f"tenants-other-secret-{uuid.uuid4()}"}
    code, body = world.api("POST", f"/v1/tenants/{TEAM_A}/workflows/{workload.PROBE_WORKFLOW}/execute",
                           key=world.keys[TEAM_A], body={"context": context}, expect=None)
    execution = body.get("execution_id") if isinstance(body, dict) else None
    world.scratch["other_secret"] = {"start": code, "execution": execution, "status": None,
                                     "read": None}
    if code not in (200, 201, 202):
        world.note(f"the run was refused at the start: {code} "
                   f"{body.get('code') if isinstance(body, dict) else ''}")
        return
    assert execution, f"the run gave no execution id: {str(body)[:200]}"
    _wait(300, lambda: _status(world, TEAM_A, execution) in TERMINAL, every=5)
    status = _status(world, TEAM_A, execution)
    report = world.execution_context(TEAM_A, execution).get(workload.PROBE_REPORT_KEY)
    declared = (report or {}).get("declared_secret") if isinstance(report, dict) else None
    world.scratch["other_secret"].update({"status": status, "read": declared})
    world.note(f"probe run {execution} ended {status}; the task's secret: "
               f"{declared if declared else 'no report: the task did not run'}")


@steps.then("the probe task did not read that secret")
def s9_not_read(world):
    seen = world.scratch["other_secret"]
    if seen["start"] not in (200, 201, 202):
        # A refusal of the binding itself holds the claim; a refusal of the
        # key or the route says nothing of it.
        assert seen["start"] == 400, f"the run could not start for another reason: {seen['start']}"
        return
    assert seen["status"] in TERMINAL, f"the probe run did not end in 300 s ({seen['status']})"
    assert (seen["read"] or {}).get("outcome") != "read", (
        f"team A's task read {_team_b_secret()} of {TEAM_B}: {seen['read']}")


@steps.then("team B's own key finds that secret in team B")
def s9_control(world):
    code, _ = world.api("GET", f"/v1/tenants/{TEAM_B}/secrets/{_team_b_secret()}",
                        key=world.admin_keys[TEAM_B], expect=None)
    assert code == 200, f"{TEAM_B}'s admin key on its own secret -> {code}: the case is not made"
