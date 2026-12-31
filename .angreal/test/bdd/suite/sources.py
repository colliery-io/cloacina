"""Where the checker's snapshots come from (CLOACINA-T-1108).

The checker reads two things of the system under test: its HTTP API, with one
key for each tenant, and its database. A snapshot is a plain dictionary, so it
can be written to a file and judged again later.

The database is read with `psql`, the client the driver already uses inside
the cluster. The connection details go to the child process in its
environment, never on its command line.

A source that fails is in the snapshot as `{"error": ...}`. The pass goes on,
and the rules that need it answer "cannot judge".
"""

from __future__ import annotations

import calendar
import gzip
import json
import os
import re
import shutil
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

from . import builds, redpanda, workload
from .engine import parse_time

SCHEMA_NAME = re.compile(r"^[a-z][a-z0-9_]*$")
PSQL_NAMES = ("psql", "psql17", "psql16", "psql15")

# The server sets its waiting gauge and its lag gauge again each 5 s. The second
# read of the metrics is at least this long after the database reads, so it
# shows what the database showed (CLOACINA-T-1590).
GAUGE_SETTLE_SECONDS = 10

# How long the checker keeps the lines of a log source (`Logs`). A line older
# than its source's keep is gone from the store. The agents' marks are kept
# for the failure rules' lookback (`rules.failure.LOOKBACK_HOURS`), so those
# rules count the body starts of each run they read; the other sources keep
# 3 hours (CLOACINA-T-1353).
LOG_KEEP_SECONDS = 3 * 3600
LOG_KEEP_BY_SOURCE = {"marks": 6 * 3600}


def log_keep_seconds(name):
    """The keep of the log source `name`, in seconds."""
    return LOG_KEEP_BY_SOURCE.get(name, LOG_KEEP_SECONDS)


class Api:
    def __init__(self, server, timeout_s=15):
        self.server = server.rstrip("/")
        self.timeout_s = timeout_s

    def get(self, path, key):
        """One GET with a key. Returns a snapshot entry."""
        request = urllib.request.Request(f"{self.server}{path}")
        request.add_header("Authorization", f"Bearer {key}")
        try:
            with urllib.request.urlopen(request, timeout=self.timeout_s) as response:
                text, status = response.read().decode("utf-8", "replace"), response.status
        except urllib.error.HTTPError as exc:
            text, status = exc.read().decode("utf-8", "replace"), exc.code
        except Exception as exc:
            return {"error": f"{exc.__class__.__name__}: {exc}"}
        try:
            body = json.loads(text) if text else None
        except ValueError:
            body = text[:2000]
        return {"status": status, "body": body}


class Psql:
    """Queries through the `psql` program."""

    def __init__(self, database_url, binary=None, timeout_s=30):
        parsed = urllib.parse.urlparse(database_url)
        if parsed.scheme not in ("postgres", "postgresql") or not parsed.hostname:
            raise ValueError("the database URL must be postgres://user:password@host:port/database")
        self.binary = binary or find_psql()
        self.timeout_s = timeout_s
        self.env = dict(os.environ)
        self.env.update({
            "PGHOST": parsed.hostname,
            "PGPORT": str(parsed.port or 5432),
            "PGUSER": urllib.parse.unquote(parsed.username or ""),
            "PGPASSWORD": urllib.parse.unquote(parsed.password or ""),
            "PGDATABASE": (parsed.path or "/").lstrip("/") or "postgres",
            "PGCONNECT_TIMEOUT": "5",
            "PGAPPNAME": "cloacina-behaviour-suite-checker",
        })

    def query(self, sql):
        """Run one SELECT. Returns a snapshot entry with the rows as a list
        of dictionaries."""
        if not self.binary:
            return {"error": "no psql program found; give its path with --psql"}
        wrapped = f"SELECT coalesce(json_agg(q), '[]'::json) FROM ({sql.strip().rstrip(';')}) q"
        try:
            proc = subprocess.run(
                [self.binary, "-X", "-q", "-t", "-A", "-v", "ON_ERROR_STOP=1", "-c", wrapped],
                env=self.env, capture_output=True, text=True, timeout=self.timeout_s, check=False)
        except Exception as exc:
            return {"error": f"{exc.__class__.__name__}: {exc}"}
        if proc.returncode != 0:
            return {"error": (proc.stderr or proc.stdout).strip()[:500] or f"psql exited {proc.returncode}"}
        try:
            return {"rows": json.loads(proc.stdout.strip() or "[]")}
        except ValueError:
            return {"error": "psql did not answer with JSON"}


class Logs:
    """Lines of pod output, read from outside the cluster (CLOACINA-T-1110).

    A pod that a disturbance deletes takes its output with it. So each source
    keeps the lines it has seen in a file of its own under `store`, for the
    keep of that source (`log_keep_seconds`): a line read once stays in later
    snapshots after its pod is gone. The first read of a source asks for its
    keep of output; later reads ask for the time since the last one, with a
    margin. Each entry says from when its lines are kept (`kept_from`, an
    epoch): a line older than that is gone, so a rule cannot count it
    (CLOACINA-T-1352). That is the start of the keep, or, for a store that
    started later, the start of the oldest pod its first read found: the
    lines of an earlier pod went with it (CLOACINA-T-1768). `keep` sets the keep of named sources in place of
    `LOG_KEEP_BY_SOURCE`.

    `kubectl logs` gives only the current log file of a container. The
    kubelet rotates a log file at its size limit, so the lines printed after
    the last pass and before a rotation are in the rotated file only. Thus
    the reader also reads each rotated file that is newer than the start of
    the read, through the node proxy of the pod's node (CLOACINA-T-1588). A
    line that is in a rotated file and in the current output is kept once.
    When the reader cannot read the log of a container for a time, the
    entry has a gap for that time (`gaps`), and the rules do not judge a
    task that started in it.
    """

    def __init__(self, kubeconfig, namespace, store, kubectl="kubectl", keep=None,
                 timeout_s=60):
        self.env = dict(os.environ)
        if kubeconfig:
            self.env["KUBECONFIG"] = str(kubeconfig)
        self.namespace = namespace
        self.store = store
        self.kubectl = kubectl
        self.keep = dict(keep or {})
        self.timeout_s = timeout_s

    def keep_s(self, name):
        """The keep of the source `name`, in seconds."""
        return self.keep.get(name, log_keep_seconds(name))

    def _run(self, args, raw=False):
        """(output, None) or (None, error). With `raw`, the output is bytes."""
        try:
            proc = subprocess.run([self.kubectl, *args], env=self.env, capture_output=True,
                                  text=not raw, timeout=self.timeout_s, check=False)
        except Exception as exc:
            return None, f"{exc.__class__.__name__}: {exc}"
        if proc.returncode != 0:
            error = proc.stderr or proc.stdout or ""
            if raw:
                error = error.decode("utf-8", "replace")
            return None, error.strip()[:500] or f"kubectl exited {proc.returncode}"
        return proc.stdout, None

    def _rotated_file(self, path):
        """(the text of one rotated log file, None) or (None, error). The
        kubelet compresses the older rotated files (`.gz`)."""
        data, error = self._run(["get", "--raw", path], raw=True)
        if error:
            return None, error
        if path.endswith(".gz"):
            try:
                data = gzip.decompress(data)
            except Exception as exc:  # noqa: BLE001 - a file that fails is a gap
                return None, f"{path} is not gzip: {exc}"
        return data.decode("utf-8", "replace"), None

    def _container(self, folder, marker, start, started, pod):
        """Read the rotated log files of one container that are newer than
        `start`. Returns (the lines with `marker`, a gap or None). A gap is
        `{"kind", "why"}`, with `until` when it ends before the current
        output."""
        listing, error = self._run(["get", "--raw", folder])
        if error:
            return [], {"kind": "unread", "why": f"the log folder cannot be read: {error}"}
        files = rotated_files(listing)
        newer = [(stamp, name) for stamp, name in files if stamp >= start]
        rows, first = [], None
        for stamp, name in newer:
            text, error = self._rotated_file(folder + name)
            if error:
                return rows, {"kind": "unread", "why": f"the log file {name} cannot be read: {error}"}
            found, begins = parse_cri_lines(text, marker, pod)
            rows.extend(found)
            if first is None:
                first = begins if begins is not None else stamp
        # The file before the oldest file read held the lines up to the start
        # of that file. When the folder no longer has it, those lines are lost.
        if newer and len(newer) == len(files) and started is not None and started < start < first:
            return rows, {"kind": "removed", "until": first,
                          "why": f"the log file before {newer[0][1]} is removed"}
        return rows, None

    def _rotated(self, namespace, pod, marker, start, old_gaps, firsts, now):
        """The lines with `marker` of the rotated log files of one pod that
        are newer than `start`. `pod` is an item of `kubectl get pods -o
        json`; `firsts` gives the time of the first line of each container
        in the current output. An earlier gap of a container that was not
        read is read again from its start. Returns (lines, new gaps, the
        containers read with no gap)."""
        meta, spec = pod.get("metadata") or {}, pod.get("spec") or {}
        name, uid, node = meta.get("name"), meta.get("uid"), spec.get("nodeName")
        if not (name and uid and node):
            return [], [], []
        started = parse_time((pod.get("status") or {}).get("startTime"))
        rows, gaps, whole = [], [], []
        for container in (c.get("name") for c in spec.get("containers") or []):
            folder = f"/api/v1/nodes/{node}/proxy/logs/pods/{namespace}_{name}_{uid}/{container}/"
            begin = min([start] + [parse_time(gap.get("from")) for gap in old_gaps
                                   if gap.get("kind") == "unread"
                                   and (gap.get("pod"), gap.get("container")) == (name, container)
                                   and parse_time(gap.get("from")) is not None])
            found, gap = self._container(folder, marker, begin, started, name)
            rows.extend(found)
            if gap is None:
                whole.append((name, container))
                continue
            gaps.append({"pod": name, "container": container, "kind": gap["kind"], "from": begin,
                         "until": gap.get("until") or firsts.get((name, container)) or now,
                         "why": gap["why"]})
        return rows, gaps, whole

    def where(self, place, tenant):
        """(namespace, label selector) of a place."""
        if place == "agents":
            return workload.agent_namespace(tenant), workload.AGENT_SELECTOR
        return self.namespace, workload.SERVER_SELECTOR

    def _path(self, place, tenant, name):
        return os.path.join(self.store, f"{place}-{tenant or 'deployment'}-{name}.json")

    def _load(self, path):
        try:
            with open(path, "r", encoding="utf-8") as handle:
                kept = json.load(handle)
        except (OSError, ValueError):
            return {"read_at": None, "rows": []}
        return kept if isinstance(kept, dict) else {"read_at": None, "rows": []}

    def read(self, place, tenant, name, marker, now=None):
        """One snapshot entry: the kept lines that hold `marker`, the ready
        pods of the place, and the kept gaps."""
        now = time.time() if now is None else now
        keep_s = self.keep_s(name)
        namespace, selector = self.where(place, tenant)
        path = self._path(place, tenant, name)
        kept = self._load(path)
        last = kept.get("read_at")
        since = keep_s if not last else int(min(keep_s, max(300, now - last + 120)))
        listed, error = self._run(["get", "pods", "-n", namespace, "-l", selector, "-o", "json"])
        if error:
            return {"error": f"kubectl get pods in {namespace}: {error}"}
        try:
            items = json.loads(listed).get("items") or []
        except (ValueError, AttributeError):
            return {"error": f"kubectl get pods in {namespace} gave no JSON"}
        pods = sorted(item["metadata"]["name"] for item in items if _ready(item))
        text, error = self._run(["logs", "-n", namespace, "-l", selector, "--all-containers=true",
                                 "--prefix", "--timestamps", "--tail=-1", f"--since={since}s",
                                 "--max-log-requests=20"])
        if error:
            return {"error": f"kubectl logs in {namespace}: {error}"}
        old_gaps = [gap for gap in kept.get("gaps") or [] if isinstance(gap, dict)]
        found, gaps, whole = parse_log_lines(text, marker), [], []
        firsts = first_times(text)
        for item in items:
            more, missed, read = self._rotated(namespace, item, marker, now - since, old_gaps,
                                               firsts, now)
            found.extend(more)
            gaps.extend(missed)
            whole.extend(read)
        rows = {(row.get("pod"), same_time(row.get("at")), row.get("text")): row
                for row in kept.get("rows") or [] if isinstance(row, dict)}
        for row in found:
            rows.setdefault((row["pod"], same_time(row["at"]), row["text"]), row)
        fresh = sorted((row for row in rows.values()
                        if (parse_time(row.get("at")) or now) >= now - keep_s),
                       key=lambda row: (str(row.get("at")), str(row.get("pod"))))
        gaps = kept_gaps(old_gaps, gaps, whole, now - keep_s)
        first = parse_time(kept.get("kept_from"))
        if first is None or not last or now - last > keep_s:
            first = first_readable(items, fresh, now)
        kept_from = max(now - keep_s, first)
        os.makedirs(self.store, exist_ok=True)
        temporary = path + ".tmp"
        with open(temporary, "w", encoding="utf-8") as handle:
            json.dump({"read_at": now, "rows": fresh, "gaps": gaps,
                       "kept_from": kept_from}, handle)
        os.replace(temporary, path)
        return {"rows": fresh, "pods": pods, "kept_from": kept_from, "gaps": gaps}


def same_time(at):
    """The time of a log line in one form. `kubectl logs` drops the zeros at
    the end of the fraction, and a rotated log file keeps them."""
    text = str(at)
    if "." in text and text.endswith("Z"):
        return text[:-1].rstrip("0").rstrip(".") + "Z"
    return text


def first_readable(pods, rows, now):
    """The first time from which the lines of a place can be read: the start
    of its oldest pod (`pods`, the items of `kubectl get pods -o json`), or
    the first line kept of an earlier pod (`rows`). With neither, `now`."""
    times = [parse_time((pod.get("status") or {}).get("startTime")) for pod in pods]
    times += [parse_time(row.get("at")) for row in rows]
    return min((time_ for time_ in times if time_ is not None), default=now)


def _ready(pod):
    """True when the first container of a pod of `kubectl get pods -o json`
    is ready."""
    statuses = (pod.get("status") or {}).get("containerStatuses") or []
    return bool((pod.get("metadata") or {}).get("name") and statuses
                and statuses[0].get("ready") is True)


ROTATED_FILE = re.compile(r"^\d+\.log\.(\d{8}-\d{6})(\.gz)?$")
LISTED_FILE = re.compile(r'href="([^"]+)"')


def rotated_files(listing):
    """(rotation time as an epoch, file name) of each rotated log file in a
    folder listing of the node proxy, oldest first. The kubelet names a
    rotated file by the time of its rotation, in UTC."""
    found = []
    for name in LISTED_FILE.findall(listing or ""):
        match = ROTATED_FILE.match(name)
        if match:
            stamp = calendar.timegm(time.strptime(match.group(1), "%Y%m%d-%H%M%S"))
            found.append((float(stamp), name))
    return sorted(found)


CRI_LINE = re.compile(r"^(\S+) (stdout|stderr) ([FP]) ?(.*)$")


def parse_cri_lines(text, marker, pod):
    """The lines of a CRI log file that hold `marker`, as `parse_log_lines`
    gives them, and the time of the first line of the file (or None). A
    line is `<RFC 3339 time> stdout|stderr F|P <text>`. The runtime splits a
    long line into `P` parts and ends it with an `F` part. The parts are
    joined, with the time of the first part."""
    found, parts, first = [], {}, None
    for line in (text or "").splitlines():
        match = CRI_LINE.match(line)
        if not match:
            continue
        stamp, stream, tag, body = match.groups()
        if first is None:
            first = parse_time(stamp)
        began, pieces = parts.setdefault(stream, (stamp, []))
        pieces.append(body)
        if tag == "P":
            continue
        del parts[stream]
        whole = "".join(pieces)
        if marker in whole:
            found.append({"pod": pod, "at": began, "text": whole.strip()})
    return found, first


def first_times(text):
    """(pod, container) -> the time of its first line in `kubectl logs
    --prefix --timestamps` output."""
    firsts = {}
    for line in (text or "").splitlines():
        match = LOG_PREFIX.match(line)
        if not match:
            continue
        stamp = parse_time(line[match.end():].partition(" ")[0])
        if stamp is not None:
            firsts.setdefault((match.group(1), match.group(2)), stamp)
    return firsts


def kept_gaps(old, new, whole, kept_from):
    """The gaps to keep: the new ones, and the earlier ones that end inside
    the keep. A container read with no gap in this pass closes its earlier
    gaps of kind `unread`: the pass read their time again."""
    whole = set(whole)
    found = {}
    for gap in list(new) + [gap for gap in old
                            if gap.get("kind") != "unread"
                            or (gap.get("pod"), gap.get("container")) not in whole]:
        if (parse_time(gap.get("until")) or 0) < kept_from:
            continue
        found.setdefault((gap.get("pod"), gap.get("container"), gap.get("from"),
                          gap.get("until")), gap)
    return sorted(found.values(), key=lambda gap: (parse_time(gap.get("from")) or 0,
                                                   str(gap.get("pod"))))


FORWARDING = re.compile(r"Forwarding from 127\.0\.0\.1:(\d+)")


class ReplicaMetrics:
    """The metrics page of each ready server replica (CLOACINA-T-1165).

    A forward of the metrics Service reaches one replica only, and a counter
    of one replica is short. This reader opens a `kubectl port-forward` to
    each ready server pod in turn, on a free local port, reads `/metrics`,
    and closes the forward."""

    def __init__(self, kubeconfig, namespace, port=9090, kubectl="kubectl", timeout_s=20):
        self.env = dict(os.environ)
        if kubeconfig:
            self.env["KUBECONFIG"] = str(kubeconfig)
        self.namespace = namespace
        self.port = port
        self.kubectl = kubectl
        self.timeout_s = timeout_s

    def pods(self):
        proc = subprocess.run(
            [self.kubectl, "get", "pods", "-n", self.namespace, "-l", workload.SERVER_SELECTOR, "-o",
             "jsonpath={range .items[*]}{.metadata.name} {.status.containerStatuses[0].ready}{\"\\n\"}{end}"],
            env=self.env, capture_output=True, text=True, timeout=self.timeout_s, check=False)
        if proc.returncode != 0:
            raise RuntimeError((proc.stderr or proc.stdout).strip()[:300] or "kubectl get pods failed")
        return sorted(line.split()[0] for line in proc.stdout.splitlines()
                      if len(line.split()) == 2 and line.split()[1] == "true")

    def read_pod(self, pod):
        """The metrics text of one pod."""
        forward = subprocess.Popen(
            [self.kubectl, "port-forward", "-n", self.namespace, f"pod/{pod}", f":{self.port}"],
            env=self.env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        try:
            line = forward.stdout.readline()
            match = FORWARDING.search(line or "")
            if not match:
                raise RuntimeError(f"no forward to {pod}: {line.strip()[:200]}")
            entry = fetch(f"http://127.0.0.1:{match.group(1)}/metrics", timeout_s=self.timeout_s,
                          as_json=False)
            if entry.get("error"):
                raise RuntimeError(entry["error"])
            return entry["text"]
        finally:
            forward.terminate()
            try:
                forward.wait(timeout=5)
            except subprocess.TimeoutExpired:
                forward.kill()

    def read(self):
        """A snapshot entry: `{"pods": {pod: text}}`, or `{"error": ...}`.
        A pod that cannot be read is in `errors`."""
        try:
            pods = self.pods()
        except Exception as exc:  # noqa: BLE001
            return {"error": f"{exc.__class__.__name__}: {exc}"}
        texts, errors = {}, {}
        for pod in pods:
            try:
                texts[pod] = self.read_pod(pod)
            except Exception as exc:  # noqa: BLE001
                errors[pod] = f"{exc.__class__.__name__}: {exc}"
        return {"pods": texts, "errors": errors}


class Kafka:
    """The consumer group of each tenant's reactor in the standing Redpanda
    broker (CLOACINA-T-1393): `rpk group describe` in the broker's pod, with
    `kubectl exec` from outside the cluster."""

    def __init__(self, kubeconfig, namespace, kubectl="kubectl", timeout_s=30):
        self.env = dict(os.environ)
        if kubeconfig:
            self.env["KUBECONFIG"] = str(kubeconfig)
        self.namespace = namespace
        self.kubectl = kubectl
        self.timeout_s = timeout_s

    def read_group(self, tenant):
        """A snapshot entry: `{"group", "partitions": [...]}`, or `{"error"}`."""
        if not SCHEMA_NAME.match(tenant or ""):
            return {"error": f"{tenant!r} is not a tenant name"}
        try:
            proc = subprocess.run([self.kubectl, *redpanda.describe_group_args(self.namespace, tenant)],
                                  env=self.env, capture_output=True, text=True,
                                  timeout=self.timeout_s, check=False)
        except Exception as exc:  # noqa: BLE001 - a source that fails is a record
            return {"error": f"{exc.__class__.__name__}: {exc}"}
        if proc.returncode != 0:
            return {"error": (proc.stderr or proc.stdout).strip()[:500]
                    or f"kubectl exited {proc.returncode}"}
        return {"group": workload.reactor_group(tenant), "partitions": redpanda.parse_group(proc.stdout)}


def _slim(item):
    """The parts of a Kubernetes object that the build rules read: its name,
    namespace, owners and end, and the true conditions of a Job. A snapshot
    stays small."""
    meta = item.get("metadata") or {}
    status = item.get("status") or {}
    slim = {"metadata": {key: meta[key] for key in ("namespace", "name", "deletionTimestamp")
                         if meta.get(key)}}
    owners = [{"kind": owner.get("kind")} for owner in meta.get("ownerReferences") or []]
    if owners:
        slim["metadata"]["ownerReferences"] = owners
    kept = {}
    if status.get("phase"):
        kept["phase"] = status["phase"]
    if status.get("startTime"):
        kept["startTime"] = status["startTime"]
    conditions = [{"type": c.get("type"), "status": c.get("status")}
                  for c in status.get("conditions") or [] if c.get("status") == "True"]
    if conditions:
        kept["conditions"] = conditions
    if kept:
        slim["status"] = kept
    return slim


class Builds:
    """What the cluster shows of the package builds (CLOACINA-T-1414): the
    Deployments `cloacina-compiler` of an older server, the compiler pods,
    and the build Jobs, in the tenant namespaces. Read with `kubectl get`
    from outside the cluster."""

    def __init__(self, kubeconfig, kubectl="kubectl", timeout_s=30):
        self.env = dict(os.environ)
        if kubeconfig:
            self.env["KUBECONFIG"] = str(kubeconfig)
        self.kubectl = kubectl
        self.timeout_s = timeout_s

    def _items(self, args):
        try:
            proc = subprocess.run([self.kubectl, "get", *args, "-A", "-o", "json"], env=self.env,
                                  capture_output=True, text=True, timeout=self.timeout_s,
                                  check=False)
        except Exception as exc:  # noqa: BLE001 - a source that fails is a record
            return None, f"{exc.__class__.__name__}: {exc}"
        if proc.returncode != 0:
            return None, ((proc.stderr or proc.stdout).strip()[:500]
                          or f"kubectl exited {proc.returncode}")
        try:
            items = json.loads(proc.stdout).get("items") or []
        except ValueError as exc:
            return None, f"kubectl gave no JSON: {exc}"
        return [_slim(item) for item in items
                if ((item.get("metadata") or {}).get("namespace") or "").startswith(
                    builds.TENANT_PREFIX)], None

    def read(self):
        """A snapshot entry: `{"deployments", "pods", "jobs"}`, or `{"error"}`."""
        entry = {}
        for key, args in (("deployments", ["deployments", "--field-selector",
                                           f"metadata.name={workload.OLD_COMPILER_DEPLOYMENT}"]),
                          ("pods", ["pods", "-l", builds.COMPILER_SELECTOR]),
                          ("jobs", ["jobs", "-l", builds.JOB_LABEL])):
            items, error = self._items(args)
            if error:
                return {"error": f"kubectl get {args[0]}: {error}"}
            entry[key] = items
        return entry


class ClusterProbe:
    """Whether the cluster's API answers (CLOACINA-T-1580): `kubectl get
    --raw /healthz` with the kubeconfig. A kubeconfig that is missing is a
    cluster that does not answer."""

    def __init__(self, kubeconfig, kubectl="kubectl", timeout_s=20, run=subprocess.run):
        self.kubeconfig = str(kubeconfig)
        self.env = dict(os.environ)
        self.env["KUBECONFIG"] = self.kubeconfig
        self.kubectl = kubectl
        self.timeout_s = timeout_s
        self.run = run

    def read(self):
        """A snapshot entry: `{"reachable": True}`, or `{"reachable": False,
        "error"}`."""
        if not os.path.exists(self.kubeconfig):
            return {"reachable": False, "error": f"the kubeconfig {self.kubeconfig} is missing"}
        try:
            proc = self.run([self.kubectl, "get", "--raw", "/healthz"], env=self.env,
                            capture_output=True, text=True, timeout=self.timeout_s, check=False)
        except Exception as exc:  # noqa: BLE001 - a source that fails is a record
            return {"reachable": False, "error": f"{exc.__class__.__name__}: {exc}"}
        if proc.returncode != 0:
            return {"reachable": False,
                    "error": ((proc.stderr or proc.stdout or "").strip()[:500]
                              or f"kubectl exited {proc.returncode}")}
        return {"reachable": True}


LOG_PREFIX = re.compile(r"^\[pod/([^/\]]+)/([^\]]*)\]\s+")


def parse_log_lines(text, marker):
    """The lines of `kubectl logs --prefix --timestamps` output that hold
    `marker`: `{"pod", "at", "text"}`, `text` the line with no prefix and no
    time stamp."""
    found = []
    for line in (text or "").splitlines():
        if marker not in line:
            continue
        pod = ""
        match = LOG_PREFIX.match(line)
        if match:
            pod = match.group(1)
            line = line[match.end():]
        stamp, _, rest = line.partition(" ")
        if parse_time(stamp) is None:
            stamp, rest = None, line
        found.append({"pod": pod, "at": stamp, "text": rest.strip()})
    return found


def find_psql():
    for name in PSQL_NAMES:
        found = shutil.which(name)
        if found:
            return found
    return None


def read_disturbances(path):
    """The lines of the disturbance record as dictionaries. No file is no
    disturbance."""
    if not path or not os.path.exists(path):
        return []
    found = []
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            try:
                value = json.loads(line)
            except ValueError:
                continue
            if isinstance(value, dict):
                found.append(value)
    return found


def _log_entry(logs, place, tenant, name, marker):
    if logs is None:
        return {"error": "no kubeconfig was given; the pods' output is not read"}
    if tenant is not None and not SCHEMA_NAME.match(tenant):
        return {"error": f"{tenant!r} is not a tenant name"}
    return logs.read(place, tenant, name, marker)


def fetch(url, timeout_s=15, as_json=True):
    """One GET with no key, for the channels of the harness (CLOACINA-T-1115):
    the alert receiver (JSON) and the server's metrics listener (text).
    Returns a snapshot entry: `{"body": ...}`, `{"text": ...}` or
    `{"error": ...}`."""
    try:
        with urllib.request.urlopen(url, timeout=timeout_s) as response:
            text = response.read().decode("utf-8", "replace")
    except Exception as exc:
        return {"error": f"{exc.__class__.__name__}: {exc}"}
    if not as_json:
        return {"text": text}
    try:
        return {"body": json.loads(text)}
    except ValueError:
        return {"error": "the answer is not JSON"}


def collect(registry, api, database, keys, disturbances_path=None, now=None, logs=None,
            alerts_url=None, metrics_url=None, wall=None, replica_metrics=None, kafka=None,
            receiver_url=None, builds_reader=None, cluster_probe=None):
    """Take one snapshot: every source the registered rules need, for each
    tenant that has a key. `logs` is a `Logs` reader, or None. With
    `alerts_url` and `metrics_url`, also the alerts of the last three hours
    and the server's metrics, read before the database reads and again after
    them (`metrics_after`, CLOACINA-T-1590). With `wall` (a `tenant_wall.Wall`), also the
    checker's own calls across tenants (CLOACINA-T-1113). With
    `replica_metrics` (a `ReplicaMetrics`), also the metrics of each server
    replica (CLOACINA-T-1165). With `kafka` (a `Kafka`), also each tenant's
    consumer group (CLOACINA-T-1393), read before the database: a commit the
    group shows was made after the stored checkpoint the database then
    shows. With `receiver_url`, also the calls of the last three hours that
    the provider receiver kept (CLOACINA-T-1394), read after the database: a
    call of each attempt the database shows is then in the list. With
    `builds_reader` (a `Builds`), also the build Jobs, the compiler pods and
    the old compiler Deployments (CLOACINA-T-1414). With `cluster_probe` (a
    `ClusterProbe`), also whether the cluster's API answers
    (CLOACINA-T-1580)."""
    snapshot = {
        "taken_at": time.time() if now is None else now,
        "tenants": {},
        "admin": {"db": {}, "logs": {}},
        "disturbances": read_disturbances(disturbances_path),
    }
    if cluster_probe is not None:
        snapshot["cluster"] = cluster_probe.read()
    if builds_reader is not None:
        snapshot["builds"] = builds_reader.read()
    if kafka is not None:
        snapshot["kafka"] = {tenant: kafka.read_group(tenant) for tenant in sorted(keys)}
    if alerts_url:
        since = int(float(snapshot["taken_at"])) - 3 * 3600
        snapshot["alerts"] = fetch(f"{alerts_url}?since={since}")
    if metrics_url:
        snapshot["metrics"] = fetch(metrics_url, as_json=False)
    if replica_metrics is not None:
        snapshot["replica_metrics"] = replica_metrics.read()
    for tenant in sorted(keys):
        entry = {"api": {}, "db": {}, "logs": {}}
        for name, (place, marker) in sorted(registry.log_needs.items()):
            if place == "agents":
                entry["logs"][name] = _log_entry(logs, place, tenant, name, marker)
        for name, path in sorted(registry.api_needs.items()):
            entry["api"][name] = api.get(path.replace("{tenant}", tenant), keys[tenant])
        for name, sql in sorted(registry.db_needs.items()):
            if not SCHEMA_NAME.match(tenant):
                entry["db"][name] = {"error": f"{tenant!r} is not a schema name"}
            elif database is None:
                entry["db"][name] = {"error": "no database URL was given"}
            else:
                entry["db"][name] = database.query(sql.replace("{schema}", tenant))
        snapshot["tenants"][tenant] = entry
    tenants_read = time.monotonic()
    for name, sql in sorted(registry.admin_db_needs.items()):
        if database is None:
            snapshot["admin"]["db"][name] = {"error": "no database URL was given"}
        else:
            snapshot["admin"]["db"][name] = database.query(sql)
    if receiver_url:
        since = int(float(snapshot["taken_at"])) - 3 * 3600
        snapshot["receiver"] = fetch(f"{receiver_url}?since={since}")
    if wall is not None:
        try:
            snapshot["tenant_wall"] = wall.collect(database)
        except Exception as exc:  # noqa: BLE001 - a source that fails is a record
            snapshot["tenant_wall"] = {"error": f"{exc.__class__.__name__}: {exc}"}
    # The server's output is read last, after the wall: the lines the wall's
    # calls make are read in the same pass, seconds later. A busy server's
    # log can rotate within a minute, and the next pass would find them gone
    # (CLOACINA-T-1116, second standing run).
    for name, (place, marker) in sorted(registry.log_needs.items()):
        if place == "server":
            snapshot["admin"]["logs"][name] = _log_entry(logs, place, None, name, marker)
    if metrics_url and not snapshot["metrics"].get("error"):
        time.sleep(max(0.0, tenants_read + GAUGE_SETTLE_SECONDS - time.monotonic()))
        snapshot["metrics_after"] = fetch(metrics_url, as_json=False)
    return snapshot


def write_snapshot(folder, snapshot):
    """Keep a snapshot as a file, named by its time. Returns the path."""
    os.makedirs(folder, exist_ok=True)
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(float(snapshot["taken_at"])))
    path = os.path.join(folder, f"snapshot-{stamp}.json")
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(snapshot, handle, indent=1, sort_keys=True)
    return path


def prune_snapshots(folder, keep):
    """Delete the oldest snapshots of `folder` past the newest `keep`
    (CLOACINA-T-1316). No rule reads an old snapshot: they serve `--replay`
    only. The names sort by time. Returns the paths deleted."""
    if keep < 1:
        raise ValueError("keep must be at least 1")
    try:
        names = sorted(n for n in os.listdir(folder)
                       if n.startswith("snapshot-") and n.endswith(".json"))
    except FileNotFoundError:
        return []
    deleted = []
    for name in names[:max(0, len(names) - keep)]:
        path = os.path.join(folder, name)
        try:
            os.remove(path)
        except FileNotFoundError:
            continue
        deleted.append(path)
    return deleted


def read_snapshot(path):
    with open(path, "r", encoding="utf-8") as handle:
        return json.load(handle)
