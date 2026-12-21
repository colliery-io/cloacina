"""The disturbance schedule of the behaviour suite (CLOACINA-T-1109).

On a schedule, something in the standing deployment is broken on purpose, so
the Failure and Capacity promises are judged against real trouble. Each
disturbance is on record, in the form the checker reads.

    angreal test bdd standing --disturb             # run the schedule until stopped
    angreal test bdd standing --disturb --dry-run   # print the schedule and the commands
    angreal test bdd standing --disturb-stop        # stop it; nothing is left half done

What each kind does:

- `kill_agent`: find an agent of one tenant with work in flight in the roster,
  and delete its pod: the agent id is the pod's name (the actuator sets
  `CLOACINA_AGENT_ID` to it, CLOACINA-T-1145). Even cycles delete it
  the plain way (SIGTERM: the agent drains, CLOACINA-T-1029); odd cycles with
  `--grace-period=0 --force` (the agent dies with its work). In every second
  turn of the tenants (`owner_cycle`) it deletes the agent that owns the
  tenant's reactor in place of one with work, as `GET /v1/health/reactors`
  names it (CLOACINA-T-1393); the record then holds `reactor` and `epoch`.
- `restart_server`: delete one pod of the server Deployment (the same two
  modes), and wait for the Deployment to be available again. A scenario can
  also ask for the server to be down across a fire time (schedules scenario
  5, CLOACINA-T-1111): the server Deployment is scaled to zero until a given
  time, then back to the replicas it had, and the runner waits for its
  rollout and the server's `/ready`. That window is not in the schedule.
- `postgres_away`: scale the Postgres Deployment to zero, wait some minutes,
  scale it back to one, and wait for the server to be ready.
- `fill_capacity`: start more held runs of `standing_hold` than the tenant's
  agents can take, through the API with that tenant's write key.
- `provider_away`: scale the Deployment of one service of the provider tasks
  to zero (`workload.PROVIDER_SERVICES`: the Postgres pod of the provider
  tasks, the receiver, the MySQL pod, the AWS Emulator), wait some minutes,
  scale it back to one, and wait for its rollout. The service turns with
  each slot of the schedule; the record holds `service`. A service with no
  Deployment in the cluster is skipped, and the log says why. The pod of each
  service keeps its data in an `emptyDir` or in memory, so the pod that
  comes back is new: it makes what the tasks need before it is ready (the
  image runs the setup script of its Secret; the relay of the emulator
  makes the buckets). One kind with the service as a field, as `kill_agent`
  has its tenant and `restart_server` its pod: the steps and the promises
  are the same for each service.

Containment. The runner acts on the suite's own k3s cluster only:

- the only program it runs is `kubectl`, never `docker`;
- every `kubectl` call names the suite's own kubeconfig file and its one
  context, with no other kubeconfig in the environment; another path is
  refused;
- before each disturbance it reads that kubeconfig and the cluster and
  refuses to act unless the kubeconfig has exactly one context and cluster,
  the cluster is the k3s of the suite (`https://localhost:6443`), and the
  cluster holds the suite's namespace and server Deployment;
- each command is checked against a short list: the verbs it may use, the
  namespaces of the suite and of the workload's tenants, and the
  Deployments it may scale (Postgres and each service of the provider tasks
  to 0 or 1; the server to 0 or to the replicas it had, read from the
  Deployment before the scale);
- the API it calls is on a loopback address.

The record. A line is written to the disturbance record before each action
(an open window) and a line with the same id after it (its end and the time
by which the system must be well again). The checker takes the last line of
an id. A second file, the run's log, holds every check, command, refusal and
skip, with its time and target. A line of the record holds `id`, `kind`,
`target` and `start` (necessary); a line with no `end` is a window still
open; after `settle_until` the window excuses nothing. The other fields
(`tenant`, `pod`, `mode`, `outcome`) are for the rules of a chapter. If a
`kill_agent` finds no agent with work in flight in `AGENT_WAIT_SECONDS`, it
is skipped, and the log says why.

Stop and recovery. `--disturb-stop` writes a stop file that the runner reads
between steps; the runner ends the disturbance in hand, scales Postgres back
or the server back to its replica count, closes the record and exits. Ctrl-C
does the same. A runner that starts closes and restores each window an
earlier runner left open. A lock file keeps one disturbance at a time across
processes (the schedule and a scenario); another one is a skip with a line
in the log. If Postgres, the server or a service does not come back, the record shows
`"recovered": false`, the schedule stops, and the runner prints the command
that brings it back by hand.

A bring-up that rolls the pods to new images (CLOACINA-T-1293) takes the
same lock, waits until no window is open or settling (CLOACINA-T-1392),
and writes a window of the kind `roll` in the same record
(`rollout.py`). It is not a kind of the schedule.

Standard library only; no angreal. Nothing here acts until a `Runner` method
is called with a real `Kube`.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

from . import hoststate, promises, workload
from .engine import format_time, merge_lines
from .sources import read_disturbances

# --- the suite's own deployment -------------------------------------------
# The same names as `standing.py` (a unit test compares the two copies).

PROJECT = "cloacina-k8s-bdd-standing"
NAMESPACE = "cloacina-bdd-standing"
RELEASE = "bdd-standing"
SERVER_DEPLOYMENT = f"{RELEASE}-cloacina-server"
POSTGRES_DEPLOYMENT = f"{RELEASE}-postgresql"
AGENT_DEPLOYMENT = "cloacina-agent"
SERVER_PODS = f"app.kubernetes.io/name=cloacina-server,app.kubernetes.io/instance={RELEASE}"
AGENT_PODS = "app.kubernetes.io/name=cloacina-agent"
# The k3s of `.angreal/files/docker-compose.k8s.yaml` writes one context named
# `default`; the harness points the host's copy at localhost:6443.
CONTEXT = "default"
CLUSTER_SERVER = "https://localhost:6443"
KUBECONFIG_NAME = "kubeconfig.host.yaml"

KINDS = tuple(promises.DISTURBANCE_TESTS)
MODES = ("sigterm", "force")
# The services of the provider tasks, by the name of their Deployment, in
# the order `provider_away` stops them.
PROVIDER_SERVICES = tuple(workload.PROVIDER_SERVICES)


def hostdir():
    """The suite's own folder on the host, as `standing.py` makes it
    (`hoststate.state_dir`)."""
    return str(hoststate.state_dir(PROJECT))


def suite_kubeconfig():
    return os.path.join(hostdir(), KUBECONFIG_NAME)


def tenant_namespace(tenant):
    """The namespace of a tenant's agents (as `world.tenant_namespace`)."""
    seg = re.sub(r"[^a-z0-9]+", "-", tenant.lower()).strip("-") or "unnamed"
    return f"cloacina-tenant-{seg}"


# --- the schedule ----------------------------------------------------------
# One place to read and change it. A cycle of four hours; one kind each hour,
# at minute 2, while the hourly six-minute task `standing_archive` of every
# tenant runs on an agent. The tenant turns with each cycle, the mode of a
# kill with every second cycle: in 24 hours each of these kinds runs six
# times, on each tenant twice, and each kill in each mode three times.
# `provider_away` has two slots in a cycle, at minute 32, after the window
# of the kind before it has closed. The service turns with each slot: in 24
# hours each of the four services is stopped three times.

CYCLE_SECONDS = 4 * 3600


class Slot:
    def __init__(self, offset_s, kind):
        self.offset_s = offset_s
        self.kind = kind


SCHEDULE = (
    Slot(0 * 3600 + 120, "kill_agent"),
    Slot(1 * 3600 + 120, "restart_server"),
    Slot(1 * 3600 + 1920, "provider_away"),
    Slot(2 * 3600 + 120, "postgres_away"),
    Slot(3 * 3600 + 120, "fill_capacity"),
    Slot(3 * 3600 + 1920, "provider_away"),
)

# How long Postgres stays away: more than two periods of the five-minute
# schedules, so a window holds two fire times and the catch-up policies
# `skip` and `run_all` give different answers (CLOACINA-T-1112).
POSTGRES_AWAY_SECONDS = 660
# How long a service of the provider tasks stays away: more than one period
# of the five-minute schedules, so each window holds a fire time, and each
# tenant has a run that finds the service away.
PROVIDER_AWAY_SECONDS = 330
# How long the runner waits for an agent of the tenant to hold a task.
AGENT_WAIT_SECONDS = 180
# Held runs a `fill_capacity` starts: twice the tenant's agent slots.
FILL_RUNS = 2 * workload.AGENTS_PER_TENANT * workload.AGENT_SLOTS
# Timeouts of the waits after an action.
ROLLOUT_TIMEOUT_SECONDS = 300
READY_TIMEOUT_SECONDS = 300
# The server down across a fire time (schedules scenario 5): the longest a
# scenario may keep it down, and the most replicas the runner scales it back to.
SERVER_DOWN_MAX_SECONDS = 600
SERVER_MAX_REPLICAS = 10

# After the action ends, the time by which the system must be well again
# (the window's `settle_until`).
SETTLE_SECONDS = {
    "kill_agent": 900,
    "restart_server": 900,
    "postgres_away": 1200,
    # The held runs drain in two waves of two minutes; the rest is slack.
    "fill_capacity": 900,
    # The first run after the service is back fires within five minutes,
    # ends, and is judged a minute later.
    "provider_away": 600,
}

# The longest an action itself can take, for the check that windows do not
# overlap.
MAX_ACTION_SECONDS = {
    "kill_agent": AGENT_WAIT_SECONDS + ROLLOUT_TIMEOUT_SECONDS + 60,
    "restart_server": ROLLOUT_TIMEOUT_SECONDS + 60,
    "postgres_away": POSTGRES_AWAY_SECONDS + ROLLOUT_TIMEOUT_SECONDS + READY_TIMEOUT_SECONDS + 60,
    "fill_capacity": 300,
    "provider_away": PROVIDER_AWAY_SECONDS + ROLLOUT_TIMEOUT_SECONDS + 60,
}


def owner_cycle(cycle):
    """True for a cycle whose `kill_agent` kills the owner of the tenant's
    reactor (CLOACINA-T-1393), not an agent with a task in flight: every
    second turn of the tenants, so each tenant has one of each a day."""
    return (cycle // len(workload.TENANTS)) % 2 == 1


class Planned:
    """One disturbance of the schedule, or one asked for now."""

    def __init__(self, at, kind, tenant, mode, cycle, pod=None, together=False, down_until=None,
                 owner=False, service=None):
        self.at = at
        self.kind = kind
        self.tenant = tenant
        self.mode = mode
        self.cycle = cycle
        # `kill_agent` only: kill the agent that owns the tenant's reactor.
        self.owner = owner
        # A pod named by a scenario (`kill_agent`, `restart_server`); None
        # lets the runner choose.
        self.pod = pod
        # `restart_server` only, asked by a scenario: every server pod at
        # once, so no replica serves until the new ones are ready.
        self.together = together
        # `restart_server` only, asked by a scenario: the server Deployment is
        # scaled to zero until this time (epoch seconds), then back.
        self.down_until = down_until
        # `provider_away` only: the service that is stopped.
        self.service = service

    def describe(self):
        mode = f" ({self.mode})" if self.mode else ""
        if self.kind == "provider_away":
            return f"{format_time(self.at)}  {self.kind} of the service {self.service}"
        if self.kind == "restart_server" and self.down_until is not None:
            return (f"{format_time(self.at)}  {self.kind} (down) of the server Deployment, "
                    f"until {format_time(self.down_until)}")
        target = self.tenant if self.kind in ("kill_agent", "fill_capacity") else (
            "one server replica" if self.kind == "restart_server" else "Postgres")
        if self.kind == "kill_agent" and self.owner:
            target = f"the owner of {self.tenant}'s reactor"
        return f"{format_time(self.at)}  {self.kind}{mode} of {target}"


def planned_at(cycle, slot):
    at = cycle * CYCLE_SECONDS + slot.offset_s
    tenant = workload.TENANTS[cycle % len(workload.TENANTS)]
    mode = MODES[cycle % 2] if slot.kind in ("kill_agent", "restart_server") else None
    service = None
    if slot.kind == "provider_away":
        # The service turns with each slot of the kind, across the cycles.
        slots = [other for other in SCHEDULE if other.kind == slot.kind]
        turn = cycle * len(slots) + slots.index(slot)
        service = PROVIDER_SERVICES[turn % len(PROVIDER_SERVICES)]
    return Planned(at, slot.kind, tenant, mode, cycle,
                   owner=slot.kind == "kill_agent" and owner_cycle(cycle), service=service)


def plan(start, end):
    """Every planned disturbance from `start` to `end` (epoch seconds)."""
    found = []
    cycle = int(start // CYCLE_SECONDS)
    while cycle * CYCLE_SECONDS <= end:
        for slot in SCHEDULE:
            item = planned_at(cycle, slot)
            if start <= item.at <= end:
                found.append(item)
        cycle += 1
    return found


def next_planned(now):
    return plan(now, now + 2 * CYCLE_SECONDS)[0]


def schedule_problems():
    """What is wrong with the schedule. Empty when it is sound."""
    found = []
    offsets = sorted(SCHEDULE, key=lambda slot: slot.offset_s)
    for slot in offsets:
        if slot.kind not in KINDS:
            found.append(f"the schedule names an unknown kind: {slot.kind}")
        if not 0 <= slot.offset_s < CYCLE_SECONDS:
            found.append(f"the slot of {slot.kind} is outside the cycle")
    for position, slot in enumerate(offsets):
        following = offsets[(position + 1) % len(offsets)]
        gap = (following.offset_s - slot.offset_s) % CYCLE_SECONDS or CYCLE_SECONDS
        need = MAX_ACTION_SECONDS.get(slot.kind, 0) + SETTLE_SECONDS.get(slot.kind, 0)
        if need >= gap:
            found.append(f"the window of {slot.kind} ({need} s) can reach the next one ({gap} s later)")
    for kind in KINDS:
        if kind not in SETTLE_SECONDS or kind not in MAX_ACTION_SECONDS:
            found.append(f"{kind} has no settle time or no longest action")
        if not any(slot.kind == kind for slot in SCHEDULE):
            found.append(f"{kind} is not in the schedule")
    per_day = {}
    for item in plan(0, 86400 - 1):
        per_day[item.kind] = per_day.get(item.kind, 0) + 1
    for kind, count in sorted(per_day.items()):
        if count < 2:
            found.append(f"{kind} runs {count} times a day; the task asks for several")
    # CLOACINA-T-1393: some kills are of a reactor's owner, some of an agent
    # with a task in flight, and each tenant has both.
    kills = [item for item in plan(0, 86400 - 1) if item.kind == "kill_agent"]
    for tenant in workload.TENANTS:
        mine = [item for item in kills if item.tenant == tenant]
        if not any(item.owner for item in mine):
            found.append(f"no kill_agent of a day kills the owner of {tenant}'s reactor")
        if all(item.owner for item in mine):
            found.append(f"no kill_agent of a day kills an agent of {tenant} with a task in flight")
    if FILL_RUNS <= workload.AGENTS_PER_TENANT * workload.AGENT_SLOTS:
        found.append("FILL_RUNS does not exceed the tenant's agent slots")
    stopped = {item.service for item in plan(0, 86400 - 1) if item.kind == "provider_away"}
    for service in PROVIDER_SERVICES:
        if service not in stopped:
            found.append(f"no provider_away of a day stops {service}")
    if PROVIDER_AWAY_SECONDS <= 300:
        found.append("PROVIDER_AWAY_SECONDS does not exceed the period of the five-minute schedules")
    return found


# --- containment ----------------------------------------------------------


class Refused(Exception):
    """A command or a disturbance the runner will not do."""


def _namespace_of(args):
    for flag in ("-n", "--namespace"):
        if flag in args:
            position = args.index(flag)
            if position + 1 < len(args):
                return args[position + 1]
    for arg in args:
        if arg.startswith("--namespace="):
            return arg.split("=", 1)[1]
    return None


def allowed_namespaces():
    return {NAMESPACE} | {tenant_namespace(tenant) for tenant in workload.TENANTS}


def check_command(args, server_replicas=None):
    """Why a kubectl command is refused, or None when it is allowed.

    `server_replicas` is the replica count the server Deployment had before
    the runner scaled it down, as the runner read it; the server may be
    scaled to 0 or to that count only, and not at all while it is unknown."""
    args = list(args)
    if not args:
        return "an empty command"
    for arg in args:
        if arg in ("-A", "--all-namespaces", "--all") or arg.startswith("--all-namespaces"):
            return f"{arg} reaches beyond the suite"
        if arg in ("--kubeconfig", "--context", "--cluster", "--server", "-s", "--user", "--token") \
                or arg.startswith(("--kubeconfig=", "--context=", "--cluster=", "--server=",
                                   "--user=", "--token=")):
            return f"{arg} is set by the runner only"
    if args[:2] == ["config", "view"]:
        return None
    namespace = _namespace_of(args)
    if namespace is None:
        return "no namespace: every command names the suite's namespace or a tenant's"
    if namespace not in allowed_namespaces():
        return f"namespace {namespace} is not the suite's"
    verb = args[0]
    if verb in ("get", "logs"):
        return None
    if verb == "delete":
        if len(args) < 3 or args[1] not in ("pod", "pods") or args[2].startswith("-"):
            return "only one pod, by name, may be deleted"
        if any(arg in ("-l", "--selector") or arg.startswith("--selector=") for arg in args):
            return "a delete names its pod; no selector"
        return None
    if verb == "scale":
        target = args[1] if len(args) >= 2 else None
        services = [f"deployment/{service}" for service in PROVIDER_SERVICES]
        if namespace != NAMESPACE or target not in (f"deployment/{POSTGRES_DEPLOYMENT}",
                                                    f"deployment/{SERVER_DEPLOYMENT}", *services):
            return ("only the suite's Postgres, its server or a service of the provider tasks "
                    "may be scaled")
        counts = [arg for arg in args if arg.startswith("--replicas")]
        if target != f"deployment/{SERVER_DEPLOYMENT}":
            if len(counts) != 1 or not re.fullmatch(r"--replicas=[01]", counts[0]):
                return "Postgres and a service of the provider tasks are scaled to 0 or 1 only"
            return None
        if not isinstance(server_replicas, int) or not 1 <= server_replicas <= SERVER_MAX_REPLICAS:
            return "the server is scaled only once the runner has read its replica count"
        if len(counts) != 1 or counts[0] not in ("--replicas=0", f"--replicas={server_replicas}"):
            return f"the server is scaled to 0 or to its {server_replicas} replicas only"
        return None
    if verb == "rollout":
        if len(args) < 3 or args[1] != "status" or not args[2].startswith("deployment/"):
            return "only `rollout status deployment/...` is allowed"
        return None
    return f"the verb {verb} is not allowed"


def _subprocess_run(argv, env, timeout):
    try:
        proc = subprocess.run(argv, env=env, capture_output=True, text=True, timeout=timeout,
                              check=False)
    except subprocess.TimeoutExpired:
        return 124, "", f"timed out after {timeout} s"
    except OSError as exc:
        return 127, "", str(exc)
    return proc.returncode, proc.stdout, proc.stderr


class Kube:
    """`kubectl` on the suite's own kubeconfig, and nothing else."""

    def __init__(self, kubeconfig, expected=None, run=None):
        expected = os.path.realpath(expected or suite_kubeconfig())
        if os.path.realpath(kubeconfig) != expected:
            raise Refused(f"the kubeconfig {kubeconfig} is not the suite's own ({expected})")
        self.kubeconfig = expected
        self._run = run or _subprocess_run
        env = {name: value for name, value in os.environ.items()
               if not name.startswith(("KUBECONFIG", "KUBE_"))}
        env["KUBECONFIG"] = self.kubeconfig
        self.env = env
        # The server Deployment's replica count, set by the runner from the
        # Deployment (or from the record of a window left open); until then
        # the server may not be scaled.
        self.server_replicas = None

    def argv(self, args):
        return ["kubectl", "--kubeconfig", self.kubeconfig, "--context", CONTEXT, *args]

    def call(self, *args, timeout=120):
        """Run one allowed command. Returns (code, stdout, stderr)."""
        why = check_command(args, server_replicas=self.server_replicas)
        if why:
            raise Refused(f"kubectl {' '.join(args)}: {why}")
        argv = self.argv(args)
        if argv[0] != "kubectl":
            raise Refused("the runner runs kubectl only")
        return self._run(argv, self.env, timeout)

    def json(self, *args):
        code, out, err = self.call(*args, "-o", "json")
        if code != 0:
            return None
        try:
            return json.loads(out)
        except ValueError:
            return None


def verify_cluster(kube):
    """Refuse unless the kubeconfig and the cluster are the suite's own.
    Returns what was checked, for the log."""
    code, out, err = kube.call("config", "view", "-o", "json")
    if code != 0:
        raise Refused(f"cannot read the kubeconfig: {err.strip()[:200]}")
    try:
        config = json.loads(out)
    except ValueError:
        raise Refused("the kubeconfig is not readable as JSON")
    contexts = [c.get("name") for c in config.get("contexts") or []]
    clusters = [(c.get("name"), (c.get("cluster") or {}).get("server"))
                for c in config.get("clusters") or []]
    if contexts != [CONTEXT]:
        raise Refused(f"the kubeconfig has the contexts {contexts}, not only {CONTEXT!r}")
    if config.get("current-context") != CONTEXT:
        raise Refused(f"the current context is {config.get('current-context')!r}, not {CONTEXT!r}")
    if len(clusters) != 1 or clusters[0][1] != CLUSTER_SERVER:
        raise Refused(f"the kubeconfig's cluster is {clusters}, not the suite's k3s at {CLUSTER_SERVER}")
    code, out, err = kube.call("get", "deployment", SERVER_DEPLOYMENT, "-n", NAMESPACE, "-o", "name")
    if code != 0 or out.strip() != f"deployment.apps/{SERVER_DEPLOYMENT}":
        raise Refused(f"the cluster has no {NAMESPACE}/{SERVER_DEPLOYMENT}: it is not the suite's "
                      f"standing deployment ({(err or out).strip()[:200]})")
    return f"context {CONTEXT}, cluster {CLUSTER_SERVER}, {NAMESPACE}/{SERVER_DEPLOYMENT} present"


# --- the API --------------------------------------------------------------


class Api:
    """The server's API on a loopback address, with a tenant's key."""

    def __init__(self, base, timeout_s=15, opener=None):
        parsed = urllib.parse.urlparse(base)
        if parsed.scheme not in ("http", "https") or parsed.hostname not in ("127.0.0.1", "localhost", "::1"):
            raise Refused(f"the API {base} is not on a loopback address: the runner talks to the "
                          "suite's forwarded server only")
        self.base = base.rstrip("/")
        self.timeout_s = timeout_s
        self._open = opener or urllib.request.urlopen

    def call(self, method, path, key=None, body=None):
        data = json.dumps(body).encode("utf-8") if body is not None else None
        request = urllib.request.Request(f"{self.base}{path}", data=data, method=method)
        if key:
            request.add_header("Authorization", f"Bearer {key}")
        if data is not None:
            request.add_header("Content-Type", "application/json")
        try:
            with self._open(request, timeout=self.timeout_s) as response:
                text, status = response.read().decode("utf-8", "replace"), response.status
        except urllib.error.HTTPError as exc:
            text, status = exc.read().decode("utf-8", "replace"), exc.code
        except Exception as exc:
            return None, f"{exc.__class__.__name__}: {exc}"
        try:
            return status, (json.loads(text) if text else None)
        except ValueError:
            return status, text[:500]


# --- the record -----------------------------------------------------------


def _append(path, value):
    folder = os.path.dirname(path)
    if folder:
        os.makedirs(folder, exist_ok=True)
    with open(path, "a", encoding="utf-8") as handle:
        handle.write(json.dumps(value, sort_keys=True) + "\n")
        handle.flush()
        os.fsync(handle.fileno())


class Record:
    """The disturbance record the checker reads, and the run's log."""

    def __init__(self, path, log_path, clock=time.time):
        self.path = path
        self.log_path = log_path
        self.clock = clock

    def log(self, event, **fields):
        line = {"at": format_time(self.clock()), "event": event}
        line.update(fields)
        _append(self.log_path, line)
        return line

    def open(self, kind, target, **fields):
        now = self.clock()
        entry = {"id": f"d-{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime(now))}-{kind}",
                 "kind": kind, "target": target, "start": format_time(now)}
        entry.update(fields)
        _append(self.path, entry)
        self.log("start", id=entry["id"], kind=kind, target=target)
        return entry

    def close(self, entry, outcome, settle_s, **fields):
        now = self.clock()
        closed = dict(entry)
        closed.update(fields)
        closed["end"] = format_time(now)
        closed["settle_until"] = format_time(now + settle_s)
        closed["outcome"] = outcome
        _append(self.path, closed)
        self.log("end", id=entry["id"], kind=entry["kind"], target=entry["target"], outcome=outcome)
        return closed

    def entries(self):
        """The record, one entry for each id (the last line of an id)."""
        return merge_lines(read_disturbances(self.path))

    def open_entries(self):
        return [entry for entry in self.entries() if not entry.get("end")]


class Lock:
    """One disturbance at a time, across processes: the schedule's runner and
    a scenario that asks for one now."""

    def __init__(self, path):
        self.path = path

    def take(self, what):
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        for _ in range(2):
            try:
                handle = os.open(self.path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            except FileExistsError:
                if self._stale():
                    os.unlink(self.path)
                    continue
                return False
            with os.fdopen(handle, "w", encoding="utf-8") as out:
                out.write(json.dumps({"pid": os.getpid(), "what": what}))
            return True
        return False

    def _stale(self):
        try:
            with open(self.path, "r", encoding="utf-8") as handle:
                pid = int(json.load(handle).get("pid"))
        except (OSError, ValueError, TypeError, AttributeError):
            return True
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            return False
        return False

    def release(self):
        try:
            os.unlink(self.path)
        except FileNotFoundError:
            pass


# --- the commands ---------------------------------------------------------
# Built in one place, so the dry run prints what a real run does.


def delete_pod_args(pod, namespace, mode):
    args = ["delete", "pod", pod, "-n", namespace, "--wait=false"]
    if mode == "force":
        args += ["--grace-period=0", "--force"]
    return args


def rollout_args(deployment, namespace, timeout_s=ROLLOUT_TIMEOUT_SECONDS):
    return ["rollout", "status", f"deployment/{deployment}", "-n", namespace, f"--timeout={timeout_s}s"]


def postgres_scale_args(replicas):
    return ["scale", f"deployment/{POSTGRES_DEPLOYMENT}", f"--replicas={replicas}", "-n", NAMESPACE]


def service_scale_args(service, replicas):
    return ["scale", f"deployment/{service}", f"--replicas={replicas}", "-n", NAMESPACE]


def service_deployment_args(service):
    return ["get", "deployment", service, "-n", NAMESPACE, "-o", "name"]


def server_scale_args(replicas):
    return ["scale", f"deployment/{SERVER_DEPLOYMENT}", f"--replicas={replicas}", "-n", NAMESPACE]


def server_deployment_args():
    return ["get", "deployment", SERVER_DEPLOYMENT, "-n", NAMESPACE]


def hold_path(tenant):
    return f"/v1/tenants/{tenant}/workflows/{workload.HOLD_WORKFLOW}/execute"


def commands_of(item):
    """The steps of a planned disturbance, as text, for the dry run."""
    guard = ["kubectl config view -o json  (one context `default`, cluster https://localhost:6443)",
             f"kubectl get deployment {SERVER_DEPLOYMENT} -n {NAMESPACE} -o name"]
    if item.kind == "kill_agent":
        ns = tenant_namespace(item.tenant)
        if item.owner:
            find = (f"GET /v1/health/reactors with the key of {item.tenant}: the owner agent of "
                    f"{workload.REACTOR} (wait up to {AGENT_WAIT_SECONDS} s)")
        else:
            find = (f"GET /v1/agents with the read key of {item.tenant}: an agent with in_flight > 0 "
                    f"(wait up to {AGENT_WAIT_SECONDS} s)")
        steps = [
            find,
            f"kubectl get pods -n {ns} -l {AGENT_PODS} -o json: a running pod named as that agent",
            "kubectl " + " ".join(delete_pod_args("<the pod of that agent>", ns, item.mode)),
            "kubectl " + " ".join(rollout_args(AGENT_DEPLOYMENT, ns)),
        ]
    elif item.kind == "restart_server" and item.down_until is not None:
        steps = [
            f"kubectl get pods -n {NAMESPACE} -l {SERVER_PODS} -o json",
            "kubectl " + " ".join(server_deployment_args()) + " -o json: its replica count N",
            "kubectl " + " ".join(server_scale_args(0)),
            f"wait until {format_time(item.down_until)} (the fire time and about 30 s; "
            f"at most {SERVER_DOWN_MAX_SECONDS} s)",
            "kubectl " + " ".join(server_scale_args("N")),
            "kubectl " + " ".join(rollout_args(SERVER_DEPLOYMENT, NAMESPACE)),
            f"GET /ready until it answers 200 (up to {READY_TIMEOUT_SECONDS} s)",
        ]
    elif item.kind == "restart_server":
        steps = [
            f"kubectl get pods -n {NAMESPACE} -l {SERVER_PODS} -o json",
            "kubectl " + " ".join(delete_pod_args("<the next server pod in turn>", NAMESPACE, item.mode)),
            "kubectl " + " ".join(rollout_args(SERVER_DEPLOYMENT, NAMESPACE)),
        ]
    elif item.kind == "postgres_away":
        steps = [
            "kubectl " + " ".join(postgres_scale_args(0)),
            f"wait {POSTGRES_AWAY_SECONDS} s",
            "kubectl " + " ".join(postgres_scale_args(1)),
            "kubectl " + " ".join(rollout_args(POSTGRES_DEPLOYMENT, NAMESPACE)),
            f"GET /ready until it answers 200 (up to {READY_TIMEOUT_SECONDS} s)",
        ]
    elif item.kind == "provider_away":
        steps = [
            "kubectl " + " ".join(service_deployment_args(item.service)) + "  (absent: a skip)",
            "kubectl " + " ".join(service_scale_args(item.service, 0)),
            f"wait {PROVIDER_AWAY_SECONDS} s",
            "kubectl " + " ".join(service_scale_args(item.service, 1)),
            "kubectl " + " ".join(rollout_args(item.service, NAMESPACE)),
        ]
    else:
        steps = [f"POST {hold_path(item.tenant)} {FILL_RUNS} times with the write key of "
                 f"{item.tenant}, context {{hold_seconds: {workload.HOLD_SECONDS}}}"]
    return guard + steps


def plan_text(start, hours=24):
    """The dry run: the schedule and the commands of the next `hours`."""
    lines = [f"Disturbance schedule: a cycle of {CYCLE_SECONDS // 3600} h, from {format_time(start)}.",
             "Each disturbance is written to the record before it acts and again when it ends.",
             ""]
    for item in plan(start, start + hours * 3600):
        tested = ", ".join(promises.DISTURBANCE_TESTS[item.kind])
        lines.append(item.describe())
        lines.append(f"    tests: {tested}; settles {SETTLE_SECONDS[item.kind]} s after it ends")
        for step in commands_of(item):
            lines.append(f"    {step}")
    lines.append("")
    lines.append("Asked for by a scenario only, not in the schedule:")
    down = Planned(start, "restart_server", workload.TENANTS[0], None, cycle=0,
                   down_until=start + 80)
    lines.append(down.describe() + "  (schedules scenario 5, a fire time 50 s away)")
    lines.append(f"    tests: {', '.join(promises.DISTURBANCE_TESTS[down.kind])}; settles "
                 f"{SETTLE_SECONDS[down.kind]} s after it ends")
    for step in commands_of(down):
        lines.append(f"    {step}")
    problems = schedule_problems()
    lines.append("")
    lines.append("schedule: " + ("sound" if not problems else "; ".join(problems)))
    return "\n".join(lines)


# --- the runner -----------------------------------------------------------


class Runner:
    def __init__(self, kube, api, keys, record, *, read_keys=None, stop_path=None, lock_path=None,
                 clock=time.time, sleep=time.sleep, out=print):
        self.kube = kube
        self.api = api
        # Write keys, tenant to key: `fill_capacity` starts runs with them.
        self.keys = dict(keys)
        # Read keys for the roster; the write keys serve when none is given.
        self.read_keys = dict(read_keys or keys)
        self.record = record
        self.stop_path = stop_path or os.path.join(hostdir(), "disturb.stop")
        self.lock = Lock(lock_path or os.path.join(hostdir(), "disturb.lock"))
        self.clock = clock
        self.sleep = sleep
        self.out = out
        # Set when a disturbance left the deployment unwell: the schedule stops.
        self.halted = None

    # -- stopping ----------------------------------------------------------

    def stop_requested(self):
        return os.path.exists(self.stop_path)

    def _wait(self, seconds, step=15, until=None):
        """Sleep up to `seconds`, a step at a time. Returns early when `until`
        gives something true, or when a stop is asked for."""
        deadline = self.clock() + seconds
        while True:
            if until is not None:
                value = until()
                if value:
                    return value
            if self.stop_requested() or self.clock() >= deadline:
                return None
            self.sleep(min(step, max(0.0, deadline - self.clock())))

    # -- one disturbance ---------------------------------------------------

    def run_now(self, kind, tenant=None, mode=None, pod=None, together=False, down_until=None,
                owner=False, service=None):
        """One disturbance now, outside the schedule (a scenario asks for it).
        `pod` names the agent or server pod to delete; it must be a running
        pod of that tenant's agents or of the server. `together` (only
        `restart_server`, no `pod`) deletes every server pod at once, each by
        its name, in one window. `down_until` (only `restart_server`, no pod,
        no mode, not `together`) scales the server Deployment to zero until
        that time (epoch seconds), then back to the replicas it had. `owner`
        (only `kill_agent`, no `pod`) kills the owner of the tenant's
        reactor. `service` (`provider_away`, and only it) names the service
        to stop. Returns the closed record entry, or None when nothing was
        done."""
        if kind not in KINDS:
            raise Refused(f"unknown kind of disturbance: {kind}")
        if (kind == "provider_away") != (service is not None):
            raise Refused("provider_away, and only it, names the service to stop")
        if owner and (kind != "kill_agent" or pod is not None):
            raise Refused("only kill_agent, with no pod named, kills the owner of a reactor")
        tenant = tenant or workload.TENANTS[0]
        if down_until is not None:
            if kind != "restart_server" or pod is not None or together or mode is not None:
                raise Refused("only restart_server, with no pod, no mode and not together, "
                              "takes the server down until a time")
            wait = down_until - self.clock()
            if not 0 < wait <= SERVER_DOWN_MAX_SECONDS:
                raise Refused(f"the server is taken down for 0 to {SERVER_DOWN_MAX_SECONDS} s only, "
                              f"not {int(wait)} s")
        elif kind in ("kill_agent", "restart_server"):
            mode = mode or MODES[0]
        elif pod is not None:
            raise Refused(f"{kind} takes no pod")
        if together and (kind != "restart_server" or pod is not None):
            raise Refused("only restart_server, with no pod named, restarts every replica together")
        return self.disturb(Planned(self.clock(), kind, tenant, mode, cycle=0, pod=pod,
                                    together=together, down_until=down_until, owner=owner,
                                    service=service))

    def disturb(self, item):
        if item.kind not in KINDS:
            raise Refused(f"unknown kind of disturbance: {item.kind}")
        if item.mode is not None and item.mode not in MODES:
            raise Refused(f"unknown mode: {item.mode}")
        if item.tenant not in workload.TENANTS:
            raise Refused(f"{item.tenant} is not a tenant of the workload")
        if item.kind == "provider_away" and item.service not in PROVIDER_SERVICES:
            raise Refused(f"{item.service} is not a service of the provider tasks")
        target = item.service or item.tenant
        try:
            checked = verify_cluster(self.kube)
        except Refused as exc:
            self.record.log("refused", kind=item.kind, target=target, reason=str(exc))
            raise
        self.record.log("checked", kind=item.kind, target=target, what=checked)
        if not self.lock.take(item.kind):
            self.record.log("skipped", kind=item.kind, target=target,
                            reason="another disturbance is running")
            return None
        try:
            return getattr(self, f"_{item.kind}")(item)
        finally:
            self.lock.release()

    def _call(self, args, timeout=120):
        code, out, err = self.kube.call(*args, timeout=timeout)
        self.record.log("command", argv=["kubectl", *args], code=code,
                        output=(err or out or "").strip()[-300:])
        return code, out, err

    def _close(self, entry, outcome, **fields):
        # A `roll` window a bring-up left open (CLOACINA-T-1293) is not a
        # kind of the schedule; it settles as long as a server restart.
        settle = SETTLE_SECONDS.get(entry["kind"], SETTLE_SECONDS["restart_server"])
        return self.record.close(entry, outcome, settle, **fields)

    # kill_agent

    def _running_pods(self, namespace, selector):
        data = self.kube.json("get", "pods", "-n", namespace, "-l", selector)
        pods = []
        for pod in (data or {}).get("items", []):
            meta, status = pod.get("metadata") or {}, pod.get("status") or {}
            if status.get("phase") == "Running" and not meta.get("deletionTimestamp"):
                pods.append(meta.get("name"))
        return sorted(name for name in pods if name)

    def server_pods(self):
        """The running pods of the server, by name."""
        return self._running_pods(NAMESPACE, SERVER_PODS)

    def agent_pods(self, tenant):
        """The running agent pods of a tenant, by name."""
        return self._running_pods(tenant_namespace(tenant), AGENT_PODS)

    def agent_pod_with_work(self, tenant):
        """(pod, agent id, in flight, why) of an agent of the tenant that holds
        a task. The agent id is its pod's name (CLOACINA-T-1145). pod is None
        when none can be named."""
        status, body = self.api.call("GET", "/v1/agents", key=self.read_keys.get(tenant))
        if status != 200 or not isinstance(body, dict):
            return None, None, 0, f"the roster answered {status}"
        agents = [a for a in body.get("items") or []
                  if a.get("tenant_id") == tenant and int(a.get("seconds_since_heartbeat") or 0) < 60]
        busy = {a.get("agent_id"): int(a.get("in_flight") or 0) for a in agents
                if int(a.get("in_flight") or 0) > 0}
        if not busy:
            return None, None, 0, f"no agent of {tenant} holds a task ({len(agents)} live)"
        namespace = tenant_namespace(tenant)
        pods = self._running_pods(namespace, AGENT_PODS)
        if not pods:
            return None, None, 0, f"no running agent pod in {namespace}"
        for agent, in_flight in sorted(busy.items(), key=lambda pair: (-pair[1], pair[0])):
            if agent in pods:
                return agent, agent, in_flight, "the pod named as the agent in the roster"
        return None, None, 0, (f"{len(busy)} of {len(agents)} agents hold a task, and no running "
                               f"pod in {namespace} has the name of one of them")

    def reactor_owner_pod(self, tenant):
        """(pod, agent id, epoch, why) of the agent that owns the tenant's
        reactor (CLOACINA-T-1393), from the server's reactor list. pod is
        None when none can be named."""
        status, body = self.api.call("GET", "/v1/health/reactors", key=self.read_keys.get(tenant))
        if status != 200 or not isinstance(body, dict):
            return None, None, None, f"the reactor list answered {status}"
        item = next((r for r in body.get("items") or [] if r.get("name") == workload.REACTOR), None)
        if item is None:
            return None, None, None, f"{tenant} has no reactor {workload.REACTOR}"
        owner, epoch = item.get("owner_agent_id"), item.get("epoch")
        if not owner:
            return None, None, epoch, f"the reactor of {tenant} has no owner"
        namespace = tenant_namespace(tenant)
        if owner not in self._running_pods(namespace, AGENT_PODS):
            return None, owner, epoch, f"the owner {owner} is not a running pod in {namespace}"
        return owner, owner, epoch, f"the owner of {workload.REACTOR} at epoch {epoch}"

    def _delete_and_wait(self, pod, namespace, mode, deployment):
        """Delete a pod and wait for its Deployment. The outcome in words."""
        code, _out, err = self._call(delete_pod_args(pod, namespace, mode))
        if code != 0:
            return f"the delete failed: {err.strip()[:200]}"
        code, _out, _err = self._call(rollout_args(deployment, namespace),
                                      timeout=ROLLOUT_TIMEOUT_SECONDS + 30)
        if code != 0:
            return f"pod deleted; {deployment} not available after {ROLLOUT_TIMEOUT_SECONDS} s"
        return f"pod deleted; {deployment} available again"

    def _kill_agent(self, item):
        namespace = tenant_namespace(item.tenant)

        # The owner of the tenant's reactor, or an agent with a task in flight.
        choose = self.reactor_owner_pod if item.owner else self.agent_pod_with_work

        def holder():
            found = choose(item.tenant)
            return found if found[0] else None

        if item.pod is not None:
            # A scenario names the pod that holds its task.
            if item.pod not in self._running_pods(namespace, AGENT_PODS):
                self.record.log("skipped", kind=item.kind, target=item.tenant,
                                reason=f"{item.pod} is not a running agent pod of {item.tenant}")
                return None
            found = (item.pod, None, None, "named by the scenario")
        else:
            found = self._wait(AGENT_WAIT_SECONDS, step=15, until=holder)
        if not found:
            _pod, _agent, _n, why = choose(item.tenant)
            self.record.log("skipped", kind=item.kind, target=item.tenant, reason=why)
            self.out(f"skipped kill_agent of {item.tenant}: {why}")
            return None
        pod, agent, held, how = found
        if item.owner:
            # `held` is the reactor's epoch.
            fields = {"reactor": workload.REACTOR, "epoch": held}
        else:
            fields = {"in_flight": held}
        entry = self.record.open("kill_agent", f"{item.tenant} pod {pod}", tenant=item.tenant,
                                 pod=pod, agent_id=agent, mode=item.mode, chosen=how, **fields)
        outcome = "interrupted"
        try:
            outcome = self._delete_and_wait(pod, namespace, item.mode, AGENT_DEPLOYMENT)
        finally:
            closed = self._close(entry, outcome)
            self.out(f"kill_agent ({item.mode}) of {item.tenant}, pod {pod}: {outcome}")
        return closed

    # restart_server

    def _restart_server(self, item):
        pods = self._running_pods(NAMESPACE, SERVER_PODS)
        if not pods:
            self.record.log("skipped", kind=item.kind, target="server", reason="no running server pod")
            return None
        if item.pod is not None and item.pod not in pods:
            self.record.log("skipped", kind=item.kind, target="server",
                            reason=f"{item.pod} is not a running server pod")
            return None
        if item.down_until is not None:
            return self._server_down(pods, item)
        if item.together:
            return self._restart_every_server(pods, item)
        pod = item.pod or pods[item.cycle % len(pods)]
        entry = self.record.open("restart_server", f"server pod {pod}", pod=pod, replicas=len(pods),
                                 mode=item.mode)
        outcome = "interrupted"
        try:
            outcome = self._delete_and_wait(pod, NAMESPACE, item.mode, SERVER_DEPLOYMENT)
        finally:
            closed = self._close(entry, outcome)
            self.out(f"restart_server ({item.mode}), pod {pod} of {len(pods)}: {outcome}")
        return closed

    def _restart_every_server(self, pods, item):
        """Every server pod at once, each deleted by its name, then one wait
        for the Deployment: one window (a scenario asks, CLOACINA-T-1111)."""
        entry = self.record.open("restart_server", "every server pod: " + ", ".join(pods),
                                 pods=list(pods), replicas=len(pods), together=True,
                                 mode=item.mode)
        outcome = "interrupted"
        try:
            failed = []
            for pod in pods:
                code, _out, err = self._call(delete_pod_args(pod, NAMESPACE, item.mode))
                if code != 0:
                    failed.append(f"{pod}: {err.strip()[:120]}")
            if failed:
                outcome = "the delete failed: " + "; ".join(failed)
            else:
                code, _out, _err = self._call(rollout_args(SERVER_DEPLOYMENT, NAMESPACE),
                                              timeout=ROLLOUT_TIMEOUT_SECONDS + 30)
                outcome = (f"pods deleted; {SERVER_DEPLOYMENT} available again" if code == 0 else
                           f"pods deleted; {SERVER_DEPLOYMENT} not available after "
                           f"{ROLLOUT_TIMEOUT_SECONDS} s")
        finally:
            closed = self._close(entry, outcome)
            self.out(f"restart_server ({item.mode}), every pod of {len(pods)} together: {outcome}")
        return closed

    def server_replicas(self):
        """The replica count the server Deployment asks for, or None."""
        data = self.kube.json(*server_deployment_args())
        try:
            return int(((data or {}).get("spec") or {}).get("replicas"))
        except (TypeError, ValueError):
            return None

    def restore_server(self, replicas):
        """Scale the server back to `replicas` and wait for its rollout and
        `/ready`. Returns the outcome in words, and whether it is well."""
        self.kube.server_replicas = replicas
        code, _out, err = self._call(server_scale_args(replicas))
        if code != 0:
            return f"the server could not be scaled back to {replicas}: {err.strip()[:200]}", False
        code, _out, _err = self._call(rollout_args(SERVER_DEPLOYMENT, NAMESPACE),
                                      timeout=ROLLOUT_TIMEOUT_SECONDS + 30)
        if code != 0:
            return (f"the server not available {ROLLOUT_TIMEOUT_SECONDS} s after it was scaled "
                    f"back to {replicas}"), False
        if self._wait_ready():
            return f"the server back to {replicas} replicas and ready", True
        return f"the server back to {replicas} replicas; not ready after {READY_TIMEOUT_SECONDS} s", False

    def _server_down(self, pods, item):
        """The server Deployment scaled to zero until `item.down_until`, then
        back to the replicas it had: one `restart_server` window, mode
        `down` (schedules scenario 5, CLOACINA-T-1111)."""
        replicas = self.server_replicas()
        if replicas is None or not 1 <= replicas <= SERVER_MAX_REPLICAS:
            self.record.log("skipped", kind=item.kind, target="server",
                            reason=f"the server Deployment's replica count is {replicas}")
            return None
        self.kube.server_replicas = replicas
        entry = self.record.open("restart_server", "the server Deployment, scaled to 0",
                                 pods=list(pods), replicas=replicas, mode="down",
                                 down_until=format_time(item.down_until))
        outcome, well = "interrupted", True
        started = self.clock()
        try:
            code, _out, err = self._call(server_scale_args(0))
            if code != 0:
                outcome = f"the scale to zero failed: {err.strip()[:200]}"
            else:
                self._wait(item.down_until - self.clock(), step=5)
                down = int(self.clock() - started)
                outcome = f"down {down} s" + (", cut short by a stop" if self.stop_requested() else "")
        finally:
            # Whatever happened, the server is brought back before the window closes.
            restored, well = self.restore_server(replicas)
            outcome = f"{outcome}; {restored}"
            closed = self._close(entry, outcome, recovered=well)
            if not well:
                self.halted = outcome
                self.out("The server did not recover. The schedule stops. Bring it back by hand:\n"
                         f"  kubectl --kubeconfig {self.kube.kubeconfig} "
                         + " ".join(server_scale_args(replicas)))
            self.out(f"restart_server (down until {format_time(item.down_until)}): {outcome}")
        return closed

    # postgres_away

    def _ready(self):
        status, _body = self.api.call("GET", "/ready")
        return status == 200

    def _wait_ready(self):
        deadline = self.clock() + READY_TIMEOUT_SECONDS
        while self.clock() < deadline:
            if self._ready():
                return True
            self.sleep(10)
        return False

    def restore_postgres(self):
        """Scale Postgres back and wait for it and the server. Returns the
        outcome in words, and whether the deployment is well."""
        code, _out, err = self._call(postgres_scale_args(1))
        if code != 0:
            return f"Postgres could not be scaled back: {err.strip()[:200]}", False
        code, _out, _err = self._call(rollout_args(POSTGRES_DEPLOYMENT, NAMESPACE),
                                      timeout=ROLLOUT_TIMEOUT_SECONDS + 30)
        if code != 0:
            return f"Postgres not available {ROLLOUT_TIMEOUT_SECONDS} s after it was scaled back", False
        if self._wait_ready():
            return "Postgres back; the server is ready", True
        return f"Postgres back; the server not ready after {READY_TIMEOUT_SECONDS} s", False

    def _postgres_away(self, item):
        entry = self.record.open("postgres_away", "postgres", away_seconds=POSTGRES_AWAY_SECONDS)
        outcome, well = "interrupted", True
        started = self.clock()
        try:
            code, _out, err = self._call(postgres_scale_args(0))
            if code != 0:
                outcome = f"the scale to zero failed: {err.strip()[:200]}"
            else:
                self._wait(POSTGRES_AWAY_SECONDS, step=10)
                away = int(self.clock() - started)
                outcome = f"away {away} s" + (", cut short by a stop" if self.stop_requested() else "")
        finally:
            # Whatever happened, Postgres is brought back before the window closes.
            restored, well = self.restore_postgres()
            outcome = f"{outcome}; {restored}"
            closed = self._close(entry, outcome, recovered=well)
            if not well:
                self.halted = outcome
                self.out("The deployment did not recover. The schedule stops. Bring it back by hand:\n"
                         f"  kubectl --kubeconfig {self.kube.kubeconfig} "
                         + " ".join(postgres_scale_args(1)))
            self.out(f"postgres_away: {outcome}")
        return closed

    # fill_capacity

    def _fill_capacity(self, item):
        key = self.keys.get(item.tenant)
        if not key:
            self.record.log("skipped", kind=item.kind, target=item.tenant, reason="no write key")
            return None
        entry = self.record.open("fill_capacity", item.tenant, tenant=item.tenant, runs=FILL_RUNS,
                                 workflow=workload.HOLD_WORKFLOW)
        statuses = []
        try:
            for _ in range(FILL_RUNS):
                if self.stop_requested():
                    break
                status, _body = self.api.call("POST", hold_path(item.tenant), key=key,
                                              body={"context": {"hold_seconds": workload.HOLD_SECONDS}})
                statuses.append(status)
        finally:
            accepted = sum(1 for s in statuses if isinstance(s, int) and 200 <= s < 300)
            outcome = f"{accepted} of {FILL_RUNS} held runs accepted"
            closed = self._close(entry, outcome, statuses=statuses)
            self.out(f"fill_capacity of {item.tenant}: {outcome}")
        return closed

    # provider_away

    def restore_service(self, service):
        """Scale a service of the provider tasks back and wait for its
        rollout: its new pod is ready when it has what the tasks need.
        Returns the outcome in words, and whether the service is well."""
        if service not in PROVIDER_SERVICES:
            return f"the record names no service of the provider tasks ({service!r})", False
        code, _out, err = self._call(service_scale_args(service, 1))
        if code != 0:
            return f"{service} could not be scaled back: {err.strip()[:200]}", False
        code, _out, _err = self._call(rollout_args(service, NAMESPACE),
                                      timeout=ROLLOUT_TIMEOUT_SECONDS + 30)
        if code != 0:
            return f"{service} not available {ROLLOUT_TIMEOUT_SECONDS} s after it was scaled back", False
        return f"{service} back", True

    def _provider_away(self, item):
        service = item.service
        code, out, _err = self._call(service_deployment_args(service))
        if code != 0 or not out.strip():
            # A deployment with no provider tasks yet: nothing to stop.
            reason = f"the cluster has no Deployment {service}"
            self.record.log("skipped", kind=item.kind, target=service, reason=reason)
            self.out(f"skipped provider_away of {service}: {reason}")
            return None
        entry = self.record.open("provider_away", f"service {service}", service=service,
                                 away_seconds=PROVIDER_AWAY_SECONDS)
        outcome, well = "interrupted", True
        started = self.clock()
        try:
            code, _out, err = self._call(service_scale_args(service, 0))
            if code != 0:
                outcome = f"the scale to zero failed: {err.strip()[:200]}"
            else:
                self._wait(PROVIDER_AWAY_SECONDS, step=10)
                away = int(self.clock() - started)
                outcome = f"away {away} s" + (", cut short by a stop" if self.stop_requested() else "")
        finally:
            # Whatever happened, the service is brought back before the window closes.
            restored, well = self.restore_service(service)
            outcome = f"{outcome}; {restored}"
            closed = self._close(entry, outcome, recovered=well)
            if not well:
                self.halted = outcome
                self.out("The service did not recover. The schedule stops. Bring it back by hand:\n"
                         f"  kubectl --kubeconfig {self.kube.kubeconfig} "
                         + " ".join(service_scale_args(service, 1)))
            self.out(f"provider_away of {service}: {outcome}")
        return closed

    # -- the schedule ------------------------------------------------------

    def recover_open(self):
        """Close and restore the disturbances an earlier runner left open.
        Not while another process holds a disturbance."""
        open_entries = self.record.open_entries()
        if not open_entries:
            return []
        if not self.lock.take("recover"):
            self.record.log("skipped", kind="recover", target="",
                            reason="another disturbance is running")
            return []
        closed = []
        try:
            for entry in open_entries:
                outcome, well = "closed by the runner after it was left open", True
                if entry.get("kind") == "postgres_away":
                    restored, well = self.restore_postgres()
                    outcome = f"{outcome}; {restored}"
                elif entry.get("kind") == "restart_server" and entry.get("mode") == "down":
                    replicas = entry.get("replicas")
                    if isinstance(replicas, int) and 1 <= replicas <= SERVER_MAX_REPLICAS:
                        restored, well = self.restore_server(replicas)
                    else:
                        restored, well = f"the record holds no replica count ({replicas!r})", False
                    outcome = f"{outcome}; {restored}"
                elif entry.get("kind") == "provider_away":
                    restored, well = self.restore_service(entry.get("service"))
                    outcome = f"{outcome}; {restored}"
                closed.append(self._close(entry, outcome, recovered=well))
                if not well:
                    self.halted = outcome
        finally:
            self.lock.release()
        return closed

    def run(self, until=None):
        """Run the schedule until a stop, a halt, or the time `until`."""
        if self.stop_requested():
            os.unlink(self.stop_path)
            self.record.log("stop file removed at start")
        self.recover_open()
        self.record.log("schedule started")
        last_at = None
        try:
            while not self.halted and not self.stop_requested():
                # Never the same planned disturbance twice, even when it took
                # no time.
                now = self.clock()
                item = next_planned(now if last_at is None else max(now, last_at + 1))
                last_at = item.at
                if until is not None and item.at > until:
                    break
                self.out(f"next: {item.describe()}")
                self._wait(item.at - self.clock(), step=30)
                if self.stop_requested():
                    break
                try:
                    self.disturb(item)
                except Refused as exc:
                    self.halted = str(exc)
                    self.out(f"refused: {exc}")
        except KeyboardInterrupt:
            self.out("interrupted")
        finally:
            # A disturbance cut by Ctrl-C is restored and closed here.
            self.recover_open()
            if self.stop_requested():
                os.unlink(self.stop_path)
            self.record.log("schedule stopped", reason=self.halted or "asked to stop")
        return 1 if self.halted else 0


def request_stop(stop_path=None):
    """Ask a running schedule to stop. It ends the current disturbance first."""
    path = stop_path or os.path.join(hostdir(), "disturb.stop")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(format_time(time.time()) + "\n")
    return path


def read_settings(path):
    """The runner's settings: the server URL and a write key for each tenant."""
    with open(path, "r", encoding="utf-8") as handle:
        value = json.load(handle)
    if not isinstance(value, dict) or not value.get("server") or not value.get("keys"):
        raise ValueError(f"{path} has no server or no keys")
    return value
