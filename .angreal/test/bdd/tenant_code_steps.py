"""Step definitions of the chapter "tenant_code" (CLOACINA-T-1079).

One scenario for each claim of the ADR CLOACINA-A-0019: on a server, tenant
code runs only on the tenant's agents and in the tenant's compiler. The
chapter runs on the standing deployment (`angreal test bdd standing
--chapter tenant_code`), on the `StandingWorld`.

The chapter has a tenant of its own, `team_d`, with its keys, its compiler
and its agent, so a scenario can take that tenant's agent away without
touching the tenants of the standing workload. `public` gets a key, a
compiler and an agent for the scenario of claim 7.

How a mark is read. The fixtures `tenant-code-*` leave a mark wherever their
code runs: load-time code, an import, a task, a poll trigger, a graph node, a
poll function. A mark holds names only (the program, the host name, the
credential names of the environment), never a value. Each mark scenario
first sees the mark where the code must run (a process on an agent, read from
the run's context or the reactor's fires), then looks for it where it must
not run: the log of every server pod, the log of the compiler's own process,
and the libraries the server process has open (`/proc/1/maps` of each server
pod). The compiler's describe child runs a package's load-time code by design
(CLOACINA-A-0019 decision 6); its stderr is captured by the compiler and is
not in the compiler pod's log, so a mark in that log is the compiler's own
process.

How a build is read (COLLIERY-I-0705, CLOACINA-T-1416). With the server's
actuator, a build is a Job `cloacina-build-<id>` in the tenant's namespace,
and no compiler pod runs between builds. The build pass deletes a Job at its
next tick after the Job ends (5 s on the standing deployment; the Job's TTL of
3600 s is the backstop). So a scenario that reads a compiler publishes a new
version of its package and reads the Job's pod while it builds: the log with
`kubectl logs -f` to its end, and the Postgres roles of its connections from
`pg_stat_activity`. Without the actuator, the driver's own compiler runs
between builds and its log is read after the build.

Where a step reads a channel that is not the public API (a pod log, a pod's
`/proc`, Postgres), it says so: that is a fact about the harness.
"""

from __future__ import annotations

import json
import os
import subprocess
import time

from .gherkin import StepRegistry
from .suite import builds

steps = StepRegistry()

CHAPTER = "tenant_code"
FEATURES = ("features/tenant_code/tenant_code_boundary.feature",)

# The chapter's own tenant. A schema name allows no hyphen.
TEAM_D = "team_d"
PUBLIC = "public"
TENANT_OF = {"team D": TEAM_D, "public": PUBLIC}

RUST_FIXTURE = "tenant-code-mark-rust"
RUST_WORKFLOW = "tenant_code_mark"
PY_FIXTURE = "tenant-code-mark-py"
PY_WORKFLOW = "tenant_code_mark_py"
GRAPH_FIXTURE = "tenant-code-graph-py"
GRAPH_REACTOR = "tenant_code_graph_rx"
POLLING_FIXTURE = "tenant-code-polling-py"
NATIVE_FIXTURE = "demo-kafka-stream-rust"
WASM_FIXTURE = "demo-constructor-rust"
WASM_WORKFLOW = "constructor_demo"

LOAD_MARK = "TENANT_CODE_LOAD_MARK"
IMPORT_MARK = "TENANT_CODE_IMPORT_MARK"
TASK_MARK = "TENANT_CODE_TASK_MARK"
POLL_MARK = "TENANT_CODE_POLL_MARK"
GRAPH_MARK = "TENANT_CODE_GRAPH_MARK"
ACCUMULATOR_MARK = "TENANT_CODE_ACCUMULATOR_MARK"
MARK_OF = {"Rust package": LOAD_MARK, "Python package": IMPORT_MARK}

ORCHESTRATOR_PROCESSES = ("cloacina-server", "cloacina-compiler")
TERMINAL = ("Completed", "Failed", "Cancelled")

# The tables of a tenant's build role (running-the-compiler.md, "The build role
# of a tenant").
BUILD_TABLES = ("workflow_packages", "workflow_registry", "package_providers", "package_artifacts")

# Library paths of the server image itself. A mapped library outside them is
# reported.
SYSTEM_LIBRARY_DIRS = ("/usr/", "/lib/", "/lib64/")

# A build Job and its pod (COLLIERY-I-0705, `BUILD_JOB_PREFIX` and
# `LABEL_BUILD` in `actuator/compiler.rs`): the Job is `cloacina-build-<id>`,
# its pod has the label `cloacina.build=<id>`, and the id is the id of the
# package row. A maintenance build has the label value `maintenance`.
BUILD_JOB_PREFIX = "cloacina-build-"
BUILD_LABEL = "cloacina.build"
MAINTENANCE = "maintenance"
# How long the chapter waits, after a build row ends, for the log of its pod
# to end, and for the build pass to delete its Job.
BUILD_LOG_END_S = 120
BUILD_JOB_GONE_S = 120


# --- the deployment ----------------------------------------------------------

def _registry_ref(world, image):
    return f"{world._registry_k8s()}/{image}:{world.tag}"


def _wait(seconds, check, every=5):
    """Call `check` until it gives something true, for at most `seconds`."""
    deadline = time.time() + seconds
    while True:
        value = check()
        if value or time.time() >= deadline:
            return value
        time.sleep(every)


def _pods(world, namespace, selector=None):
    """name -> pod, for the pods of a namespace (with a label selector)."""
    args = ["get", "pods", "-n", namespace]
    if selector:
        args += ["-l", selector]
    data = world.kubectl_json(*args) or {}
    return {pod["metadata"]["name"]: pod for pod in data.get("items", [])}


def _server_pods(world):
    pods = _pods(world, world.ns, "app.kubernetes.io/name=cloacina-server")
    assert pods, "no server pod found: a look for a mark there would be a false absence"
    return pods


def _driver_compiler_pods(world, tenant):
    """Without `--chart-actuator`: the pods of the long-running compiler that
    the driver applied for a tenant (or the chart's own compiler, for
    public): (namespace, name, pod)."""
    if tenant == PUBLIC:
        # With the fleet compilers off, the chart's own compiler serves public.
        return [(world.ns, name, pod) for name, pod in _pods(world, world.ns).items()
                if "-compiler" in name and not name.startswith("cloacina-compiler-")]
    prefix = "cloacina-compiler-" + tenant.replace("_", "-") + "-"
    return [(world.ns, name, pod) for name, pod in _pods(world, world.ns).items()
            if name.startswith(prefix)]


def _build_pods(world, tenant, build_id):
    """The pods that build one row: (namespace, name, pod). With the server's
    actuator, the pod of the build Job `cloacina-build-<id>` (label
    `cloacina.build`, COLLIERY-I-0705); else the driver's compiler."""
    if world.chart_compilers:
        namespace = world.tenant_namespace(tenant)
        return [(namespace, name, pod)
                for name, pod in _pods(world, namespace, f"{BUILD_LABEL}={build_id}").items()]
    return _driver_compiler_pods(world, tenant)


def _is_build_pod(name, pod):
    labels = (pod.get("metadata") or {}).get("labels") or {}
    return (name.startswith(BUILD_JOB_PREFIX) or "compiler" in name
            or labels.get("app.kubernetes.io/name") == "cloacina-compiler")


def _agent_pod_names(world, tenant):
    return {name for name, pod in _pods(world, world.tenant_namespace(tenant)).items()
            if not _is_build_pod(name, pod)}


def _live_agents(world, tenant):
    _, roster = world.api("GET", "/v1/agents", key=world.bootstrap_key, expect=(200,))
    items = roster.get("items", []) if isinstance(roster, dict) else []
    return [agent for agent in items if agent.get("tenant_id") == tenant]


def _set_agents(world, tenant, count):
    """Bring a tenant to `count` agents: the driver's Deployment, or the
    server's actuator when it makes the agents."""
    if not world.chart_compilers:
        world.kubectl("scale", "deploy/cloacina-agent", "-n", world.tenant_namespace(tenant),
                      f"--replicas={count}")
        return
    for _ in range(4):
        _, fleet = world.api("GET", f"/v1/tenants/{tenant}/fleet", key=world.bootstrap_key,
                             expect=(200,))
        desired = int((fleet or {}).get("desired_count") or 0)
        if desired == count:
            return
        route = "provision" if desired < count else "deprovision"
        world.api("POST", f"/v1/tenants/{tenant}/fleet/{route}", key=world.bootstrap_key,
                  expect=(200, 201, 202, 204))
    raise AssertionError(f"{tenant} did not reach a desired count of {count} agents")


# With the server's actuator, a tenant with a poll trigger or a reactor keeps
# one agent (CLOACINA-T-1077, CLOACINA-A-0024): a desired count of 0 is held
# at 1 (CLOACINA-T-1420). So the chapter takes team D's agent away as a
# crash does: a quota of no pods in the tenant's namespace, then the agent
# pods deleted. The actuator still wants one agent, and the quota refuses
# its pod.
NO_PODS_QUOTA = "tenant-code-no-pods"
AGENT_DEPLOYMENT = "cloacina-agent"


def _has_no_pods_quota(world, tenant):
    return world.kubectl_json("get", "resourcequota", NO_PODS_QUOTA,
                              "-n", world.tenant_namespace(tenant)) is not None


def _stop_agents(world, tenant):
    """Leave a tenant with no agent, and no agent that can start."""
    if not world.chart_compilers:
        _set_agents(world, tenant, 0)
        return
    namespace = world.tenant_namespace(tenant)
    world.kubectl("delete", "resourcequota", NO_PODS_QUOTA, "-n", namespace, "--ignore-not-found")
    world.kubectl("create", "quota", NO_PODS_QUOTA, "--hard=pods=0", "-n", namespace)
    for name in sorted(_agent_pod_names(world, tenant)):
        world.kubectl("delete", "pod", name, "-n", namespace, "--wait=false", "--ignore-not-found")


def _start_agents(world, tenant):
    """Let a tenant's agent start again."""
    if not world.chart_compilers:
        _set_agents(world, tenant, 1)
        return
    namespace = world.tenant_namespace(tenant)
    world.kubectl("delete", "resourcequota", NO_PODS_QUOTA, "-n", namespace, "--ignore-not-found")
    # The ReplicaSet waits longer after each pod the quota refused; a restart
    # makes a new ReplicaSet, which makes its pod at once.
    world.kubectl("rollout", "restart", f"deploy/{AGENT_DEPLOYMENT}", "-n", namespace)


def _ensure_tenant(world, tenant):
    """Keys, a compiler and one live agent for a tenant. Called again on a
    deployment that has them, it only checks the agent."""
    if tenant not in world.keys:
        if tenant != PUBLIC:
            code, body = world.api("POST", "/v1/tenants", key=world.bootstrap_key,
                                   body={"name": tenant}, expect=None)
            if code not in (200, 201, 409) and "exists" not in str(body):
                raise AssertionError(f"creating tenant {tenant} -> {code}: {str(body)[:300]}")
        world.api("POST", f"/v1/tenants/{tenant}/limits", key=world.bootstrap_key,
                  body={"max_agents": 2}, expect=(200, 201))
        for role, holder in (("write", world.keys), ("admin", world.admin_keys)):
            _, created = world.api("POST", f"/v1/tenants/{tenant}/keys", key=world.bootstrap_key,
                                   body={"name": f"{tenant}-tenant-code-{role}", "role": role},
                                   expect=(200, 201))
            holder[tenant] = created["key"]
        if not world.chart_compilers:
            if tenant != PUBLIC:
                world.deploy_compiler(tenant, _registry_ref(world, "cloacina-compiler"))
            world.deploy_agent(tenant, _registry_ref(world, "cloacina-agent"))
    # A scenario that stopped with its agent taken away left the quota.
    if world.chart_compilers and _has_no_pods_quota(world, tenant):
        _start_agents(world, tenant)
    if not _live_agents(world, tenant):
        _set_agents(world, tenant, 1)
    have = _wait(240, lambda: _live_agents(world, tenant))
    assert have, f"{tenant} has no registered agent after 240 s"


# --- runs ------------------------------------------------------------------------

def _execute(world, tenant, workflow, timeout_s=180):
    """Start a run by the API, retried until the tenant's runner has loaded
    the workflow. Returns the execution id."""
    deadline = time.time() + timeout_s
    last = None
    while time.time() < deadline:
        code, body = world.api("POST", f"/v1/tenants/{tenant}/workflows/{workflow}/execute",
                               key=world.keys[tenant], body={"context": {}}, expect=None)
        if 200 <= code < 300 and isinstance(body, dict):
            found = body.get("execution_id") or body.get("id")
            if found:
                return found
        last = (code, str(body)[:200])
        time.sleep(3)
    raise AssertionError(f"no run of {workflow} in {tenant} started in {timeout_s} s; last: {last}")


def _status(world, tenant, execution_id, timeout_s=300):
    deadline = time.time() + timeout_s
    last = None
    while time.time() < deadline:
        code, body = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution_id}",
                               key=world.keys[tenant], expect=None)
        if code == 200 and isinstance(body, dict):
            last = body.get("status")
            if last in TERMINAL:
                return last
        time.sleep(3)
    raise AssertionError(f"run {execution_id} did not finish in {timeout_s} s; last status {last!r}")


def _run_to_end(world, tenant, workflow):
    """Run a workflow to its end. Returns (status, context of the run)."""
    execution_id = _execute(world, tenant, workflow)
    status = _status(world, tenant, execution_id)
    # Read from the run's context in postgres: the API has no field for it.
    return status, world.execution_context(tenant, execution_id)


def _pinned_version(detail, package):
    """The version of `package` that a run is pinned to, from the run's
    detail (CLOACINA-T-1372), or None."""
    for entry in (detail or {}).get("packages") or []:
        if entry.get("package_name") == package:
            return entry.get("version")
    return None


def _run_of_version(world, tenant, workflow, package, version, timeout_s=300):
    """Run a workflow to its end on `version` of `package`. A run is pinned at
    its start to the version the server has loaded (CLOACINA-T-1192), and a
    server loads a new version some seconds after its build: a run started
    before that runs the version before, to its end. Such a run is noted and
    the workflow is run again (CLOACINA-T-1419). Returns (status, context
    of the run)."""
    deadline = time.time() + timeout_s
    while True:
        execution_id = _execute(world, tenant, workflow)
        status = _status(world, tenant, execution_id)
        _, detail = world.api("GET", f"/v1/tenants/{tenant}/executions/{execution_id}",
                              key=world.keys[tenant], expect=(200,))
        pinned = _pinned_version(detail, package)
        if pinned == version:
            return status, world.execution_context(tenant, execution_id)
        world.note(f"a run of {workflow} started on {package} {pinned}, not {version}: "
                   f"{status}; the server had not loaded {version} yet")
        if time.time() >= deadline:
            raise AssertionError(f"no run of {workflow} on {package} {version} in {timeout_s} s; "
                                 f"the last was on {pinned}")
        time.sleep(5)


# --- where code ran ------------------------------------------------------------

def _on_an_agent(world, tenant, facts, what):
    """Assert that a mark was made in a process on an agent of the tenant."""
    assert isinstance(facts, dict) and facts, f"{what}: no mark: the code did not run, or the run lost it"
    names = _agent_pod_names(world, tenant)
    world.note(f"{what}: process {facts.get('process')} on {facts.get('hostname')}, "
               f"credential names: {facts.get('orchestrator_credentials_in_environment') or 'none'}")
    assert facts.get("process") not in ORCHESTRATOR_PROCESSES, (
        f"{what} ran in the process {facts.get('process')}")
    assert not facts.get("orchestrator_credentials_in_environment"), (
        f"{what} ran where the orchestrator's credentials are: "
        f"{facts.get('orchestrator_credentials_in_environment')}")
    assert facts.get("hostname") in names, (
        f"{what} ran on {facts.get('hostname')}, which is not a pod of {tenant}'s agents "
        f"({', '.join(sorted(names)) or 'none'})")


def _log_marks(world, namespace, pod, marker):
    """The marked lines of one pod's log, parsed."""
    proc = world.kubectl("logs", "-n", namespace, pod, "--all-containers=true", check=False)
    return _marks_in_text((proc.stdout or "") + (proc.stderr or ""), marker)


def _no_mark_in_server(world, marker, what):
    seen = []
    for name in sorted(_server_pods(world)):
        marks = _log_marks(world, world.ns, name, marker)
        world.note(f"server pod {name}: {len(marks)} line(s) with the mark of {what}")
        seen.extend(f"{name} (process {mark.get('process')})" for mark in marks)
    assert not seen, f"the mark of {what} is in the server's log: {'; '.join(seen)}"


def _marks_in_text(text, marker):
    """The marked lines of a log text, parsed."""
    found = []
    seen = set()
    for line in (text or "").splitlines():
        line = line.strip()
        start = line.find(marker)
        if start < 0 or line in seen:
            continue
        seen.add(line)
        try:
            # The JSON object after the marker; a worker's line has more
            # after it (its pid).
            mark, _ = json.JSONDecoder().raw_decode(line[start + len(marker):].strip())
            found.append(mark)
        except json.JSONDecodeError:
            found.append({"unparsed": True})
    return found


def _no_mark_in_build(world, marker, what):
    """No line of the log of the compiler process that built the scenario's
    new version carries the mark. The log was read while the build ran
    (`_follow_build`): a build Job's pod is gone soon after the build."""
    build = world.scratch.get("build")
    assert build, "the scenario made no new build: a look at a compiler log would be a false absence"
    assert build["logs"], (
        f"no log of the build of {build['name']} {build['version']} was read: "
        "a look there would be a false absence")
    seen = []
    for pod, text in sorted(build["logs"].items()):
        # The control: the log is the log of this build, not of another one.
        assert build["id"] in text, (
            f"the log of {pod} does not name the build {build['id']}: it is not the log of this build")
        marks = _marks_in_text(text, marker)
        world.note(f"compiler process of the build in {pod}: {len(marks)} line(s) with the mark of {what}")
        seen.extend(f"{pod} (process {mark.get('process')}, describe mode "
                    f"{mark.get('describe_mode')})" for mark in marks)
    assert not seen, f"the mark of {what} is in the log of the compiler's own process: {'; '.join(seen)}"


# --- a new build, followed while it runs -------------------------------------------

def _new_version():
    """A version that no earlier run published: the build pass starts a build
    Job only for a row that waits for a build."""
    return f"0.1.{int(time.time())}"


def _start_log_follow(world, namespace, pod):
    """`kubectl logs -f` of a pod into a file, until its containers end."""
    path = world.home / f"build-log-{pod}-{os.urandom(3).hex()}.txt"
    handle = path.open("w")
    proc = subprocess.Popen(["kubectl", "logs", "-f", "-n", namespace, pod, "--all-containers=true"],
                            env=world._kube_env(), stdout=handle, stderr=subprocess.STDOUT, text=True)
    return proc, handle, path


def _job_gone(world, namespace, name):
    proc = world.kubectl("get", "job", name, "-n", namespace, "--ignore-not-found",
                         "-o", "name", check=False)
    return proc.returncode == 0 and not (proc.stdout or "").strip()


def _follow_build(world, tenant, fixture, version, timeout_s=900):
    """Publish `version` of a fixture and follow its build: the log of the
    pod that builds it, read to its end, and the Postgres roles of the pod's
    connections while it runs. Returns the build: tenant, name, version, id,
    row, logs (pod -> text), roles (pod -> list of samples)."""
    key = world.keys[tenant]
    archive = world.pack(world.stage_fixture(fixture, version=version))
    code, out, err = world.publish_archive(archive, tenant=tenant, key=key)
    assert code == 0, f"publishing {fixture} {version} to {tenant} failed: {(err or out)[-300:]}"
    build = {"tenant": tenant, "name": fixture, "version": version, "id": None, "row": None,
             "logs": {}, "roles": {}}
    followers = {}
    deadline = time.time() + timeout_s
    try:
        while True:
            rows = [r for r in world.list_versions(tenant, fixture, key=key) or []
                    if r.get("version") == version]
            if rows:
                build["row"] = rows[0]
                build["id"] = rows[0].get("id")
            if build["id"]:
                for namespace, name, pod in _build_pods(world, tenant, build["id"]):
                    phase = (pod.get("status") or {}).get("phase")
                    if (world.chart_compilers and name not in followers
                            and phase in ("Running", "Succeeded", "Failed")):
                        followers[name] = _start_log_follow(world, namespace, name)
                    if phase == "Running" and (pod.get("status") or {}).get("podIP"):
                        roles = _roles_of_pod(world, pod)
                        if roles:
                            build["roles"].setdefault(name, []).append(roles)
            status = (build["row"] or {}).get("build_status")
            if status in ("success", "failed"):
                break
            assert time.time() < deadline, (
                f"{fixture} {version} in {tenant} did not end its build in {timeout_s} s; "
                f"last status {status!r}")
            time.sleep(2)
        ended = time.time()
        if world.chart_compilers:
            for name, (proc, handle, path) in followers.items():
                try:
                    proc.wait(timeout=BUILD_LOG_END_S)
                except subprocess.TimeoutExpired:
                    world.note(f"the log of {name} did not end {BUILD_LOG_END_S} s after the build")
                handle.flush()
                build["logs"][name] = path.read_text()
            namespace = world.tenant_namespace(tenant)
            job = BUILD_JOB_PREFIX + build["id"]
            gone = _wait(BUILD_JOB_GONE_S, lambda: _job_gone(world, namespace, job), every=1)
            world.note(f"build Job {job}: {len(followers)} pod(s) followed; deleted by the build pass "
                       + (f"{int(time.time() - ended)} s after the build ended" if gone
                          else f"not yet {BUILD_JOB_GONE_S} s after the build ended"))
        else:
            # The driver's compiler runs between builds: its log stays.
            for namespace, name, _pod in _build_pods(world, tenant, build["id"]):
                proc = world.kubectl("logs", "-n", namespace, name, "--all-containers=true", check=False)
                build["logs"][name] = (proc.stdout or "") + (proc.stderr or "")
    finally:
        for proc, handle, _path in followers.values():
            if proc.poll() is None:
                proc.kill()
            handle.close()
    row = build["row"]
    assert row.get("build_status") == "success", (
        f"{fixture} {version} did not build in {tenant}: {builds.error_text(row.get('build_error'))}")
    if world.chart_compilers:
        assert followers, (
            f"no pod of the build Job {BUILD_JOB_PREFIX}{build['id']} was seen while it ran")
    return build


def _in_service(world, tenant, name, version):
    key = world.keys[tenant]
    deadline = time.time() + 60
    while time.time() < deadline:
        active = world.active_version(tenant, name, key=key)
        if active and active.get("version") == version:
            return active
        world.api("POST", f"/v1/tenants/{tenant}/workflows/{name}/versions/{version}/activate",
                  key=key, body={}, expect=None)
        time.sleep(2)
    raise AssertionError(f"{name} {version} is built but did not come into service")


def _remove_older_new_versions(world, tenant, name, keep):
    """Remove the versions that earlier runs of the chapter made, so the
    standing deployment does not keep one more build each run. `0.1.0` stays:
    the other scenarios use it."""
    key = world.keys[tenant]
    for row in world.list_versions(tenant, name, key=key) or []:
        version = row.get("version")
        if version in (keep, "0.1.0") or row.get("active") or row.get("build_status") == "building":
            continue
        world.remove_version(tenant, name, version, key=key)


def _foreign_libraries(maps_text):
    """The mapped libraries of a process that are not of the image itself:
    a `.so` outside the system folders, or executable memory from a memfd
    that is not a WASM image. Names only."""
    found = set()
    for line in maps_text.splitlines():
        parts = line.split(None, 5)
        if len(parts) < 6:
            continue
        perms, path = parts[1], parts[5].strip()
        if path.startswith("/memfd:"):
            if "x" in perms and "wasm" not in path:
                found.add(path)
            continue
        if not path.startswith("/"):
            continue
        name = path.rsplit("/", 1)[-1]
        if (".so" in name) and not path.startswith(SYSTEM_LIBRARY_DIRS):
            found.add(path)
    return sorted(found)


# --- psql with its errors ----------------------------------------------------------

def _psql(world, sql):
    """One SQL text in the deployment's postgres, as its admin. Returns
    (exit code, stdout, stderr): a refusal by Postgres is on stderr."""
    target = world._postgres_target()
    proc = world.kubectl("exec", target, "-n", world.ns, "--",
                         "env", "PGPASSWORD=cloacina", "psql", "-U", "cloacina", "-d", "cloacina",
                         "-v", "ON_ERROR_STOP=1", "-tAc", sql, check=False)
    return proc.returncode, (proc.stdout or "").strip(), (proc.stderr or "").strip()


def _roles_of_pod(world, pod):
    """The Postgres roles of the connections from one pod, by its IP."""
    ip = (pod.get("status") or {}).get("podIP")
    assert ip, f"pod {pod['metadata']['name']} has no IP"
    code, out, err = _psql(world, "SELECT DISTINCT usename FROM pg_stat_activity "
                                  f"WHERE client_addr = '{ip}'::inet ORDER BY 1")
    assert code == 0, f"reading pg_stat_activity failed: {err[:200]}"
    return [line for line in out.splitlines() if line]


def _refused(world, role, sql):
    """Run `sql` as `role` (SET ROLE). Returns (refused, what Postgres said)."""
    code, _out, err = _psql(world, f'SET ROLE "{role}"; {sql}')
    refused = code != 0 and "permission denied" in err
    # What Postgres said: its ERROR line, not the last line (which is
    # kubectl's own, about the exit code).
    said = next((line for line in err.splitlines() if "ERROR" in line), "")
    return refused, (said or (err.splitlines()[-1] if err else f"exit {code}"))


# --- Background ------------------------------------------------------------------

@steps.given("a shared orchestrator runs in Kubernetes with tenant compilers and agents")
def bg_orchestrator(world):
    code, _ = world.api("GET", "/v1/agents", key=world.bootstrap_key, expect=None)
    assert code == 200, f"the orchestrator's agent roster answered {code}"
    world.note("compilers and agents made by the server's actuator: "
               f"{'yes' if world.chart_compilers else 'no, by the driver'}")


@steps.given("team D has its own tenant, keys, compiler and agent")
def bg_team_d(world):
    _ensure_tenant(world, TEAM_D)


# --- packages in service ----------------------------------------------------------------

@steps.given(r"(team D|public) has the (Rust|Python) mark package in service")
def given_mark_package(world, who, language):
    tenant = TENANT_OF[who]
    fixture = RUST_FIXTURE if language == "Rust" else PY_FIXTURE
    row = world.ensure_version(tenant, fixture, fixture, "0.1.0", key=world.keys[tenant])
    world.note(f"{tenant}: {fixture} {row.get('version')} in service, build {row.get('build_status')}")


@steps.given(r"(team D|public) has a new build of the (Rust|Python) mark package in service")
def given_new_build(world, who, language):
    # A build Job lives only while it builds, and a short time after (until
    # the next tick of the build pass), so the chapter makes a build and reads
    # its pod while it runs.
    tenant = TENANT_OF[who]
    fixture = RUST_FIXTURE if language == "Rust" else PY_FIXTURE
    build = _follow_build(world, tenant, fixture, _new_version())
    _in_service(world, tenant, fixture, build["version"])
    _remove_older_new_versions(world, tenant, fixture, build["version"])
    world.note(f"{tenant}: {fixture} {build['version']} built (row {build['id']}) and in service")
    world.scratch["build"] = build


@steps.given("team D has the Rust mark package and the Python mark package in service")
def given_both_mark_packages(world):
    for language in ("Rust", "Python"):
        given_mark_package(world, "team D", language)


@steps.given("team D has the graph mark package in service")
def given_graph_package(world):
    world.ensure_version(TEAM_D, GRAPH_FIXTURE, GRAPH_FIXTURE, "0.1.0", key=world.keys[TEAM_D])


@steps.given("the tenant public has a key, a compiler and an agent")
def given_public(world):
    _ensure_tenant(world, PUBLIC)
    assert world.chart_compilers or _driver_compiler_pods(world, PUBLIC), (
        "no compiler serves public: the chart's compiler is off and no fleet compiler is set")


# --- Scenarios 1, 2, 7: load-time code and import --------------------------------------

@steps.when(r"(team D|public) runs the (Rust|Python) mark workflow")
def when_run_mark(world, who, language):
    tenant = TENANT_OF[who]
    workflow = RUST_WORKFLOW if language == "Rust" else PY_WORKFLOW
    status, context = _run_to_end(world, tenant, workflow)
    world.note(f"{tenant}: the run of {workflow} ended {status}")
    assert status == "Completed", f"the run of {workflow} in {tenant} ended {status}"
    world.scratch["tenant"] = tenant
    world.scratch["context"] = context
    world.scratch["language"] = language


@steps.then(r"the task of the run left its mark in a process on an agent of (team D|public)")
def then_task_on_agent(world, who):
    _on_an_agent(world, TENANT_OF[who], world.scratch["context"].get("task_mark"), "the task")


@steps.then(r"the package's (load-time code|import) ran in that same process")
def then_load_in_task_process(world, kind):
    context = world.scratch["context"]
    key = "load_mark_in_this_process" if kind == "load-time code" else "import_mark_in_this_process"
    loaded = context.get(key)
    task = context.get("task_mark") or {}
    # The control: the mark is made, so its absence elsewhere means something.
    assert isinstance(loaded, dict) and loaded.get("moment") in ("load", "import"), (
        f"the package's {kind} left no mark in the process of its task: the mark itself is broken")
    # The pid can differ from the task's: a worker forked after the load
    # keeps the facts of the process that loaded.
    world.note(f"{kind} ran in process {loaded.get('process')} (pid {loaded.get('pid')}) "
               f"on {loaded.get('hostname')}; the task ran in pid {task.get('pid')}")
    assert loaded.get("hostname") == task.get("hostname"), (
        f"the {kind} mark is of another pod than the task's: {loaded} / {task}")
    assert loaded.get("process") not in ORCHESTRATOR_PROCESSES, (
        f"the {kind} ran in the process {loaded.get('process')}")


@steps.then(r"no log line of the server carries the mark of the (Rust package|Python package)")
def then_no_mark_server(world, what):
    _no_mark_in_server(world, MARK_OF[what], f"the {what}")


@steps.then(r"no log line of the build's compiler process carries the mark of the (Rust package|Python package)")
def then_no_mark_compiler(world, what):
    _no_mark_in_build(world, MARK_OF[what], f"the {what}")


@steps.then("the server process has no library of a tenant open")
def then_no_foreign_library(world):
    # The server's list of loaded libraries, read from outside: /proc/1/maps
    # of each server pod. It needs `cat` in the server image.
    found = {}
    for name in sorted(_server_pods(world)):
        proc = world.kubectl("exec", "-n", world.ns, name, "--", "cat", "/proc/1/maps", check=False)
        assert proc.returncode == 0, (
            f"could not read /proc/1/maps of {name}: {(proc.stderr or '').strip()[:200]}")
        libraries = _foreign_libraries(proc.stdout or "")
        world.note(f"server pod {name}: {len(libraries)} mapped librar(y/ies) outside the image")
        if libraries:
            found[name] = libraries
    assert not found, f"the server process has libraries open that are not of its image: {found}"


@steps.then(r"the build of (team D|public) connects to Postgres with the role ([a-z0-9_]+\$build)")
def then_compiler_role(world, who, role):
    # The roles were read from `pg_stat_activity` by the pod's IP while the
    # build ran (`_follow_build`): after the build its pod is gone.
    tenant = TENANT_OF[who]
    build = world.scratch.get("build")
    assert build and build["tenant"] == tenant, f"the scenario made no new build in {tenant}"
    seen = build["roles"]
    world.note(f"Postgres roles of the connections of the build of {build['name']} "
               f"{build['version']} in {tenant}, read while it ran: "
               f"{ {name: sorted({r for sample in samples for r in sample}) for name, samples in seen.items()} }")
    if not world.chart_compilers:
        world.note("the driver applied this compiler with the admin URL; the server makes "
                   "build Jobs with the build role only with --chart-actuator")
    assert seen, (f"no connection of the build of {tenant} was seen while it ran: "
                  "a look there would be a false absence")
    wrong = {name: samples for name, samples in seen.items()
             if any(sample != [role] for sample in samples)}
    assert not wrong, f"the build of {tenant} connects with {wrong}, not only with {role}"


# --- Scenario 3: the default chart -----------------------------------------------------------

def _helm_template(world, *sets):
    args = ["helm", "template", "tenant-code-check", str(world.root / "charts" / "cloacina-server")]
    for value in sets:
        args += ["--set", value]
    return subprocess.run(args, capture_output=True, text=True, check=False)


@steps.when("the chart is rendered with its default values")
def when_render_default(world):
    # The bundled database is the only value given: a render with no
    # database at all stops at that check first.
    world.scratch["render"] = _helm_template(world, "postgresql.enabled=true")


@steps.then("the render is refused until the install says where the agents come from")
def then_render_refused(world):
    proc = world.scratch["render"]
    world.note(f"helm template with the default values: exit {proc.returncode}: "
               f"{(proc.stderr or '').strip()[-200:]}")
    assert proc.returncode != 0, "the chart renders with no fleet and no single trust"
    assert "runs tenant tasks only on agents" in (proc.stderr or ""), (
        f"the render failed for another reason: {(proc.stderr or '').strip()[-300:]}")


@steps.when("the chart is rendered with the Kubernetes actuator and nothing else")
def when_render_actuator(world):
    world.scratch["render"] = _helm_template(world, "postgresql.enabled=true",
                                             "fleet.actuator=kubernetes")


@steps.then("the server it renders does not run with single trust")
def then_render_no_single_trust(world):
    proc = world.scratch["render"]
    assert proc.returncode == 0, f"the render failed: {(proc.stderr or '').strip()[-300:]}"
    text = proc.stdout or ""
    assert "--single-trust" not in text, "the rendered server runs with --single-trust"
    assert "CLOACINA_SINGLE_TRUST" not in text, "the rendered server sets CLOACINA_SINGLE_TRUST"


@steps.then("the server of this deployment does not run with single trust")
def then_live_no_single_trust(world):
    data = world.kubectl_json("get", "deploy", f"{world.release}-cloacina-server", "-n", world.ns)
    assert data, "the server Deployment was not found"
    wrong = []
    for container in data["spec"]["template"]["spec"].get("containers", []):
        if "--single-trust" in (container.get("args") or []) + (container.get("command") or []):
            wrong.append(f"{container['name']}: --single-trust")
        for env in container.get("env") or []:
            if env.get("name") == "CLOACINA_SINGLE_TRUST" and str(env.get("value", "")).lower() not in ("", "false", "0"):
                wrong.append(f"{container['name']}: CLOACINA_SINGLE_TRUST={env.get('value')}")
    assert not wrong, f"the server runs with single trust: {wrong}"


@steps.when("team D runs both mark workflows")
def when_run_both(world):
    world.scratch["runs"] = {}
    for workflow in (RUST_WORKFLOW, PY_WORKFLOW):
        status, context = _run_to_end(world, TEAM_D, workflow)
        world.scratch["runs"][workflow] = (status, context)
        world.note(f"{workflow}: {status}")


@steps.then("every task of the mark packages ran on an agent")
def then_every_task_on_agent(world):
    for workflow, (status, context) in sorted(world.scratch["runs"].items()):
        assert status == "Completed", f"the run of {workflow} ended {status}"
        _on_an_agent(world, TEAM_D, context.get("task_mark"), f"the task of {workflow}")


# --- Scenario 4: a reactor with no agent -----------------------------------------------------

def _fires(world):
    code, body = world.api("GET", f"/v1/health/reactors/{GRAPH_REACTOR}/fires?limit=20",
                           key=world.keys[TEAM_D], expect=None)
    # 404: the server has not loaded the reactor's package yet.
    assert code in (200, 404), f"the fires of {GRAPH_REACTOR} answered {code}"
    return body.get("items", []) if code == 200 and isinstance(body, dict) else []


def _fire(world):
    """Fire the reactor. Returns the fires recorded before it."""
    before = {fire.get("fired_at") for fire in _fires(world)}
    deadline = time.time() + 120
    while True:
        code, body = world.api("POST", f"/v1/health/reactors/{GRAPH_REACTOR}/fire",
                               key=world.keys[TEAM_D], body={"mode": "force_fire"}, expect=None)
        if code == 200 or time.time() >= deadline:
            break
        time.sleep(3)  # the reactor is not registered yet
    assert code == 200, f"firing {GRAPH_REACTOR} answered {code}: {str(body)[:200]}"
    return before


def _new_fires(world, before):
    return [fire for fire in _fires(world) if fire.get("fired_at") not in before]


def _fire_and_wait(world, timeout_s=240):
    """Fire the reactor and wait for the fire to be recorded. Returns it."""
    before = _fire(world)
    found = _wait(timeout_s, lambda: _new_fires(world, before))
    assert found, f"the fire of {GRAPH_REACTOR} was not recorded in {timeout_s} s"
    return found[0]


def _reactor_health(world):
    code, body = world.api("GET", "/v1/health/reactors", key=world.keys[TEAM_D], expect=None)
    assert code == 200, f"the reactors of {TEAM_D} answered {code}"
    for reactor in (body or {}).get("items", []):
        if reactor.get("name") == GRAPH_REACTOR:
            return reactor.get("health")
    return None


def _graph_where(fire):
    """The facts the graph node returned, wherever the output put them."""
    def find(value):
        if isinstance(value, dict):
            if value.get("moment") == "graph":
                return value
            for inner in value.values():
                hit = find(inner)
                if hit:
                    return hit
        if isinstance(value, list):
            for inner in value:
                hit = find(inner)
                if hit:
                    return hit
        return None

    return find(fire.get("outputs"))


@steps.given("a firing of team D's reactor ran on an agent of team D")
def given_fire_on_agent(world):
    fire = _fire_and_wait(world)
    world.note(f"fire with an agent: ok={fire.get('ok')}, error={fire.get('error')}")
    assert fire.get("ok"), f"the firing with an agent failed: {fire.get('error')}"
    _on_an_agent(world, TEAM_D, _graph_where(fire), "the graph node")


@steps.when("team D has no live agent")
def when_no_agent(world):
    _stop_agents(world, TEAM_D)
    gone = _wait(300, lambda: not _live_agents(world, TEAM_D))
    world.note(f"team D's agents in the roster after the scale to 0: {len(_live_agents(world, TEAM_D))}")
    assert gone, "team D still has an agent in the roster after 300 s"


@steps.when("team D fires its reactor")
def when_fire(world):
    world.scratch["fires_before"] = _fire(world)


@steps.then("the reactor has no owner and the firing does not run")
def then_fire_waits(world):
    # The server takes the reactor from its dead agent at the sweep.
    unassigned = _wait(240, lambda: _reactor_health(world) == {"state": "unassigned"}, every=5)
    world.note(f"the reactor with no agent: {_reactor_health(world)}")
    assert unassigned, f"the reactor still has an owner 240 s after its agent left: {_reactor_health(world)}"
    time.sleep(20)
    ran = _new_fires(world, world.scratch["fires_before"])
    assert not ran, f"a firing ran with no agent of the tenant: {str(ran)[:300]}"


@steps.when("team D has an agent again")
def when_agent_again(world):
    _start_agents(world, TEAM_D)
    back = _wait(300, lambda: _live_agents(world, TEAM_D))
    assert back, "team D has no agent in the roster 300 s after the scale to 1"


@steps.then("the firing that waited ran on an agent of team D")
def then_waited_fire_ran(world):
    found = _wait(300, lambda: _new_fires(world, world.scratch["fires_before"]), every=5)
    assert found, "the firing that waited did not run in 300 s after an agent came back"
    fire = found[0]
    world.note(f"the firing that waited: ok={fire.get('ok')}, error={fire.get('error')}")
    assert fire.get("ok"), f"the firing that waited failed: {fire.get('error')}"
    _on_an_agent(world, TEAM_D, _graph_where(fire), "the graph node")


@steps.then("no log line of the server carries the mark of the graph")
def then_no_graph_mark(world):
    _no_mark_in_server(world, GRAPH_MARK, "the graph node")


# --- Scenario 5: a poll trigger ---------------------------------------------------------------

@steps.when("the poll trigger of the Rust mark package has fired a run")
def when_poll_fired(world):
    def polled():
        code, body = world.api("GET", f"/v1/tenants/{TEAM_D}/executions?workflow={RUST_WORKFLOW}&limit=20",
                               key=world.keys[TEAM_D], expect=None)
        if code != 200 or not isinstance(body, dict):
            return None
        for run in body.get("items", []):
            if run.get("status") != "Completed":
                continue
            context = world.execution_context(TEAM_D, run["id"])
            if isinstance(context.get("poll_mark"), dict):
                return context
        return None

    # The trigger polls each 60 s.
    context = _wait(300, polled, every=10)
    assert context, "no completed run fired by the poll trigger in 300 s"
    world.scratch["context"] = context


@steps.then("the poll trigger's code ran in a process on an agent of team D")
def then_poll_on_agent(world):
    _on_an_agent(world, TEAM_D, world.scratch["context"].get("poll_mark"), "the poll trigger")


@steps.then("no log line of the server carries the poll trigger's mark")
def then_no_poll_mark(world):
    _no_mark_in_server(world, POLL_MARK, "the poll trigger")


# --- Scenario 6: native provider, Python accumulator, WASM provider -----------------------------

def _stage_with_workspace(world, fixture, replace=None):
    """Stage a fixture whose manifests name `__WORKSPACE__`: it becomes the
    workspace the compiler image carries (`--dev-workspace /workspace`)."""
    directory = world.stage_fixture(fixture)
    for path in list(directory.rglob("Cargo.toml")) + list(directory.rglob("package.toml")) + \
            list(directory.rglob("*.rs")):
        text = path.read_text()
        changed = text.replace("__WORKSPACE__", "/workspace")
        for old, new in (replace or {}).items():
            changed = changed.replace(old, new)
        if changed != text:
            path.write_text(changed)
    return directory


def _publish_and_settle(world, directory, name, version):
    archive = world.pack(directory)
    code, out, err = world.publish_archive(archive, tenant=TEAM_D, key=world.keys[TEAM_D])
    # On a deployment that ran the chapter before, the version is there.
    already = "already exists" in (err or out)
    assert code == 0 or already, f"the upload of {name} {version} was refused: {(err or out)[-300:]}"
    return world.wait_build_status(TEAM_D, name, {"success", "failed"}, key=world.keys[TEAM_D],
                                   version=version)


@steps.when("team D publishes a package whose stream source is a native provider")
def when_publish_native(world):
    directory = _stage_with_workspace(world, NATIVE_FIXTURE)
    world.scratch["row"] = _publish_and_settle(world, directory, NATIVE_FIXTURE, "0.1.1")


@steps.when("team D publishes a Python package with a polling accumulator")
def when_publish_polling(world):
    directory = world.stage_fixture(POLLING_FIXTURE)
    row = _publish_and_settle(world, directory, POLLING_FIXTURE, "0.1.0")
    assert row.get("build_status") == "success", (
        f"the package with a polling accumulator is {row.get('build_status')}: "
        f"{builds.error_text(row.get('build_error'))}")


@steps.then("the polling accumulator's code ran in a process on an agent of team D")
def then_accumulator_on_agent(world):
    def marked():
        for pod in sorted(_agent_pod_names(world, TEAM_D)):
            marks = _log_marks(world, world.tenant_namespace(TEAM_D), pod, ACCUMULATOR_MARK)
            if marks:
                # The mark names its process; the pod is the one that logged it.
                return [dict(mark, hostname=pod) for mark in marks]
        return None

    # The reactor is given to an agent, then the accumulator polls each 2 s.
    marks = _wait(300, marked, every=10)
    assert marks, "no agent of team D logged the polling accumulator's mark in 300 s"
    _on_an_agent(world, TEAM_D, marks[-1], "the polling accumulator")


@steps.then("the package with the native provider is built and in service")
def then_native_built(world):
    # Its reactor runs in a worker on an agent of the tenant, which opens the
    # provider (CLOACINA-A-0024); the server loads the package from its
    # metadata and opens nothing.
    row = world.scratch["row"]
    world.note(f"native provider package: build_status={row.get('build_status')}")
    assert row.get("build_status") == "success", (
        f"the package with a native provider is {row.get('build_status')}: "
        f"{builds.error_text(row.get('build_error'))}")
    active = _wait(60, lambda: (world.active_version(TEAM_D, NATIVE_FIXTURE, key=world.keys[TEAM_D]) or {})
                   .get("version") == "0.1.1")
    assert active, "the package with a native provider did not come into service"


@steps.then("no log line of the server carries the mark of the polling accumulator")
def then_no_accumulator_mark(world):
    _no_mark_in_server(world, ACCUMULATOR_MARK, "the polling accumulator")


@steps.when("team D publishes a package whose task uses a WASM provider")
def when_publish_wasm(world):
    # Versions no earlier run published, so the chapter runs again on a
    # deployment that ran it before (CLOACINA-T-1116, standing run 14).
    inside = _new_version()
    world.scratch["wasm_inside"] = inside
    world.scratch["wasm_outside"] = f"0.1.{int(inside.rsplit('.', 1)[1]) + 1}"
    directory = _stage_with_workspace(world, WASM_FIXTURE, replace={
        'version = "0.1.2"': f'version = "{inside}"',
    })
    world.scratch["row"] = _publish_and_settle(world, directory, WASM_FIXTURE, inside)


@steps.then("that package is built and in service")
def then_wasm_built(world):
    row = world.scratch["row"]
    inside = world.scratch["wasm_inside"]
    world.note(f"WASM provider package {inside}: build_status={row.get('build_status')}")
    assert row.get("build_status") == "success", (
        f"the package with a WASM provider is {row.get('build_status')}: "
        f"{builds.error_text(row.get('build_error'))}")
    active = _wait(60, lambda: (world.active_version(TEAM_D, WASM_FIXTURE, key=world.keys[TEAM_D]) or {})
                   .get("version") == inside)
    assert active, f"the package with a WASM provider ({inside}) did not come into service"


@steps.then("a run of it reads the file its grant allows")
def then_wasm_reads(world):
    status, context = _run_of_version(world, TEAM_D, WASM_WORKFLOW, WASM_FIXTURE,
                                      world.scratch["wasm_inside"])
    world.note(f"WASM provider run: {status}, bytes read inside the grant: "
               f"{context.get('sandbox_read_bytes')}")
    assert status == "Completed", f"the run with the WASM provider ended {status}"
    assert int(context.get("sandbox_read_bytes") or 0) > 0, "the provider read nothing inside its grant"


@steps.when("team D publishes a version whose WASM provider reads outside its grant")
def when_publish_wasm_outside(world):
    # The grant stays `ro:/etc`; the path moves out of it.
    outside = world.scratch["wasm_outside"]
    directory = _stage_with_workspace(world, WASM_FIXTURE, replace={
        'version = "0.1.2"': f'version = "{outside}"',
        'path = "/etc/hostname"': 'path = "/proc/self/environ"',
    })
    row = _publish_and_settle(world, directory, WASM_FIXTURE, outside)
    assert row.get("build_status") == "success", (
        f"the version that reads outside its grant did not build: {builds.error_text(row.get('build_error'))}")
    active = _wait(60, lambda: (world.active_version(TEAM_D, WASM_FIXTURE, key=world.keys[TEAM_D]) or {})
                   .get("version") == outside)
    assert active, f"version {outside} did not come into service"


@steps.then("a run of that version fails, and nothing outside the grant was read")
def then_wasm_refused(world):
    status, context = _run_of_version(world, TEAM_D, WASM_WORKFLOW, WASM_FIXTURE,
                                      world.scratch["wasm_outside"])
    world.note(f"run that reads outside the grant: {status}, bytes: {context.get('sandbox_read_bytes')}")
    assert status == "Failed", f"the run that reads outside the provider's grant ended {status}"
    assert not context.get("sandbox_read_bytes"), "the provider read a file outside its grant"


# --- Scenario 8: the compiler's credential ------------------------------------------------------

@steps.then(r"that role can read team D's build tables")
def then_build_role_reads_own(world):
    role = f"{TEAM_D}$build"
    refused, said = _refused(world, role, f"SELECT count(*) FROM {TEAM_D}.workflow_packages")
    world.note(f"{role} reads {TEAM_D}.workflow_packages: {'refused: ' + said if refused else 'yes'}")
    assert not refused, f"{role} cannot read its own build table: {said}"


@steps.then("Postgres refuses that role a read of another tenant's tables")
def then_build_role_other_tenant(world):
    role = f"{TEAM_D}$build"
    wrong = []
    for other in ("team_a", "team_b"):
        for table in ("workflow_packages", "workflow_executions"):
            refused, said = _refused(world, role, f"SELECT count(*) FROM {other}.{table}")
            world.note(f"{role} reads {other}.{table}: {said if refused else 'allowed'}")
            if not refused:
                wrong.append(f"{other}.{table}")
    assert not wrong, f"Postgres let {role} read: {', '.join(wrong)}"


@steps.then("Postgres refuses that role a read of the server's own tables in public and cloacina_global")
def then_build_role_public(world):
    role = f"{TEAM_D}$build"
    wrong = []
    # The global tables are in the schema `cloacina_global` (CLOACINA-T-1080);
    # `public` keeps the public tenant's own tables.
    for table in ("cloacina_global.api_keys", "cloacina_global.fleet_agents",
                  "public.secrets", "public.workflow_executions"):
        refused, said = _refused(world, role, f"SELECT count(*) FROM {table}")
        world.note(f"{role} reads {table}: {said if refused else 'allowed'}")
        if not refused and "does not exist" not in said:
            wrong.append(table)
    assert not wrong, f"Postgres let {role} read: {', '.join(wrong)}"


@steps.then("no build role has a right outside its own tenant's build tables")
def then_no_build_role_outside(world):
    # The same question as the checker's rule `tenant_code.build_role_reach`.
    from .suite.rules import tenant_code as rules_of_chapter

    code, out, err = _psql(world, f"SELECT coalesce(json_agg(q), '[]'::json) FROM "
                                  f"({rules_of_chapter.BUILD_ROLE_REACH_SQL}) q")
    assert code == 0, f"reading the rights of the build roles failed: {err[:200]}"
    wrong = rules_of_chapter.build_role_faults(json.loads(out or "[]"))
    world.note(f"build roles with a right outside their build tables: {len(wrong)}")
    assert not wrong, "; ".join(wrong[:20])


# --- Scenario 9: a package built before the change -------------------------------------------------

@steps.when("the stored description of the Rust mark package is removed, as for a package built before the change")
def when_remove_document(world):
    code, out, err = _psql(world, f"UPDATE {TEAM_D}.workflow_packages SET metadata_document = NULL, "
                                  "metadata_document_version = NULL, describe_error = NULL "
                                  f"WHERE package_name = '{RUST_FIXTURE}' AND build_status = 'success'")
    assert code == 0 and out.startswith("UPDATE") and out != "UPDATE 0", (
        f"no stored description was removed: {out or err[:200]}")
    world.note(f"removed in postgres: {out}")
    world.scratch["removed_at"] = time.time()


@steps.then("team D's compiler describes the package again with no publish")
def then_described_again(world):
    # With the server's actuator, a maintenance build Job describes it
    # (`--maintenance`, COLLIERY-I-0705). The pod is short; the chapter notes
    # the ones it sees and does not need to see one.
    maintenance = set()

    def described():
        if world.chart_compilers:
            maintenance.update(_pods(world, world.tenant_namespace(TEAM_D),
                                     f"{BUILD_LABEL}={MAINTENANCE}"))
        code, out, _err = _psql(world, f"SELECT count(*) FROM {TEAM_D}.workflow_packages "
                                       f"WHERE package_name = '{RUST_FIXTURE}' AND build_status = 'success' "
                                       "AND metadata_document IS NOT NULL AND describe_error IS NULL")
        return code == 0 and out not in ("", "0")

    _, detail = world.api("GET", f"/v1/tenants/{TEAM_D}/workflows/{RUST_FIXTURE}",
                          key=world.keys[TEAM_D], expect=None)
    if isinstance(detail, dict):
        world.note(f"while it has no description: not_loaded_reason={detail.get('not_loaded_reason')}, "
                   f"describe_error={detail.get('describe_error')}")
    done = _wait(600, described, every=3)
    world.note(f"described again {int(time.time() - world.scratch['removed_at'])} s after the removal: {bool(done)}")
    if world.chart_compilers:
        world.note(f"maintenance build pods seen: {', '.join(sorted(maintenance)) or 'none'}")
    assert done, "the compiler did not describe the package again in 600 s"


@steps.then("a new run of the Rust mark workflow completes on an agent of team D")
def then_runs_again(world):
    status, context = _wait(300, lambda: _try_run(world), every=10) or ("never started", {})
    assert status == "Completed", f"the run after the new description ended {status}"
    _on_an_agent(world, TEAM_D, context.get("task_mark"), "the task after the new description")


def _try_run(world):
    try:
        return _run_to_end(world, TEAM_D, RUST_WORKFLOW)
    except AssertionError:
        return None


# --- Scenario 10: the server's tenant pools ------------------------------------------------------

# The role of a tenant's server pool is `<tenant>$server` (CLOACINA-T-1080,
# `server_role_name` in `database/admin.rs`).
TEAM_D_SERVER = f"{TEAM_D}$server"


@steps.then("team D has a server role that the server's database user may take")
def then_pool_role(world):
    # The pool logs in as the admin user and takes the role with `SET ROLE`
    # at each checkout (CLOACINA-T-1080), so `pg_stat_activity` shows the
    # login user only: the step reads the role and its membership instead.
    code, out, err = _psql(world, f"SELECT pg_has_role(current_user, '{TEAM_D_SERVER}', 'MEMBER')")
    assert code == 0, f"reading the role {TEAM_D_SERVER} failed: {err[:200]}"
    world.note(f"the database user may take {TEAM_D_SERVER}: {out}")
    assert out == "t", f"the server's database user may not take the role {TEAM_D_SERVER}"


@steps.then("Postgres refuses team D's server role a read of another tenant's tables")
def then_tenant_role_refused(world):
    wrong = []
    for other in ("team_a", "team_b"):
        refused, said = _refused(world, TEAM_D_SERVER, f"SELECT count(*) FROM {other}.workflow_executions")
        world.note(f"{TEAM_D_SERVER} reads {other}.workflow_executions: {said if refused else 'allowed'}")
        if not refused:
            wrong.append(other)
    assert not wrong, f"Postgres let the role {TEAM_D_SERVER} read the tables of {', '.join(wrong)}"


@steps.then("team D's server role can read team D's own tables")
def then_tenant_role_own(world):
    refused, said = _refused(world, TEAM_D_SERVER, f"SELECT count(*) FROM {TEAM_D}.workflow_executions")
    assert not refused, f"the role {TEAM_D_SERVER} cannot read its own tables: {said}"
