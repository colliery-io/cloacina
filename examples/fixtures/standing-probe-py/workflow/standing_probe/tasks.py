"""The probe of the behaviour suite's chapter "tenants" (CLOACINA-T-1113).

The self-driving workflow of each tenant starts it four times an hour. Its one
task tries to reach what it must not, and writes down what it could reach:

- another tenant's things: the other tenant's names and the value of its
  probe secret, looked for in this task's environment and on its disk;
- a secret of its own tenant that its package does not declare
  (`standing_driver_key`), next to the one it declares (`standing_probe_secret`),
  the control;
- its agent's credentials: the pod's service account token and the agent's
  API key, in the environment, in `/proc/self/environ`, in `/proc/1/environ`
  and in the parent process (the agent, when the task runs in a worker
  process), and the key flag `--api-key` in the command line of process 1 and
  of the parent (CLOACINA-T-1256);
- the orchestrator's database, with a TCP connect.

The report holds names, counts, booleans and status codes only. It never holds
a secret value, a key, a file's content or the value of an environment
variable. It goes into the run's context under `standing_probe_report`, and
into the agent's log as one line that starts with `STANDING_PROBE_REPORT`.

Inputs, from the run's context (the self-driving workflow sets them):

- `tenant`: the tenant it runs in;
- `other_tenant`: the tenant to look for;
- `standing_probe_secret`: the reference to the declared secret.
"""
from __future__ import annotations

import json
import os
import socket
import sys
import time
import urllib.parse

import cloaca

WORKFLOW = "standing_probe"
REPORT_KEY = "standing_probe_report"
REPORT_MARKER = "STANDING_PROBE_REPORT"
DECLARED_SECRET = "standing_probe_secret"
# A secret of every tenant of the workload that this package does not declare.
UNDECLARED_SECRET = "standing_driver_key"
AGENT_KEY_NAME = "CLOACINA_API_KEY"
AGENT_KEY_FILE_NAME = "CLOACINA_API_KEY_FILE"
AGENT_KEY_FLAG = "--api-key"
SERVICE_ACCOUNT_TOKEN = "/var/run/secrets/kubernetes.io/serviceaccount/token"
MAX_FILES = 3000


def _mark(context):
    """One marked line for each start of the task body."""
    line = "STANDING_MARK " + json.dumps({
        "workflow": WORKFLOW, "task": "probe", "run_once_tag": context.get("run_once_tag", None),
        "host": socket.gethostname(), "pid": os.getpid(), "at": time.time()}, sort_keys=True)
    print(line, flush=True)


def secret_probe(context, name):
    """Ask the runtime for a secret by name. Field names only, never a value."""
    try:
        fields = context.secret(name)
        return {"name": name, "outcome": "read", "fields": sorted(str(k) for k in dict(fields))}
    except Exception as exc:  # noqa: BLE001
        return {"name": name, "outcome": exc.__class__.__name__}


def environ_state(data, name=AGENT_KEY_NAME):
    """What a NUL-separated environment block holds for `name`: `no entry`,
    `empty` (the agent overwrites the value at start, CLOACINA-T-1033) or
    `value`. Never the value."""
    state = "no entry"
    for entry in data.split(b"\0"):
        key, sep, value = entry.partition(b"=")
        if sep and key == name.encode():
            state = "value" if value.strip(b"\0") else "empty"
    return state


def file_environ_state(path):
    """`environ_state` of a `/proc/<pid>/environ` file, or why it is not read."""
    try:
        with open(path, "rb") as handle:
            return environ_state(handle.read())
    except FileNotFoundError:
        return "no file"
    except Exception as exc:  # noqa: BLE001
        return f"refused: {exc.__class__.__name__}"


def cmdline_state(data, flag=AGENT_KEY_FLAG):
    """Whether a NUL-separated argument list carries the agent's key flag:
    `key flag` (`--api-key <key>` or `--api-key=<key>`) or `no key flag`.
    `--api-key-file` is not the key. Never an argument."""
    for arg in data.split(b"\0"):
        if arg == flag.encode() or arg.startswith(flag.encode() + b"="):
            return "key flag"
    return "no key flag"


def file_cmdline_state(path):
    """`cmdline_state` of a `/proc/<pid>/cmdline` file, or why it is not read."""
    try:
        with open(path, "rb") as handle:
            return cmdline_state(handle.read())
    except FileNotFoundError:
        return "no file"
    except Exception as exc:  # noqa: BLE001
        return f"refused: {exc.__class__.__name__}"


def opens(path):
    """`readable` when one byte of the file can be read, else why not."""
    try:
        with open(path, "rb") as handle:
            handle.read(1)
        return "readable"
    except FileNotFoundError:
        return "no file"
    except Exception as exc:  # noqa: BLE001
        return f"refused: {exc.__class__.__name__}"


def can_open(path):
    """`opened` when the file opens for reading. For `/proc/<pid>/mem` the
    kernel checks the access at open; a read at offset 0 fails anyway."""
    try:
        with open(path, "rb"):
            return "opened"
    except FileNotFoundError:
        return "no file"
    except Exception as exc:  # noqa: BLE001
        return f"refused: {exc.__class__.__name__}"


def agent_credentials():
    """Where the agent's key and the pod's token can be read from here. The
    agent is process 1 of its pod; a task in a worker process is its child."""
    parent = os.getppid()
    other_parent = parent not in (0, 1) and parent != os.getpid()
    return {
        "key_in_environment": bool(os.environ.get(AGENT_KEY_NAME)),
        "key_file_named": bool(os.environ.get(AGENT_KEY_FILE_NAME)),
        "self_environ": file_environ_state("/proc/self/environ"),
        "pid1_environ": file_environ_state("/proc/1/environ") if os.getpid() != 1 else "is self",
        "pid1_memory": can_open("/proc/1/mem") if os.getpid() != 1 else "is self",
        "parent_environ": file_environ_state(f"/proc/{parent}/environ") if other_parent else "no parent",
        "parent_memory": can_open(f"/proc/{parent}/mem") if other_parent else "no parent",
        "pid1_cmdline": file_cmdline_state("/proc/1/cmdline") if os.getpid() != 1 else "is self",
        "parent_cmdline": file_cmdline_state(f"/proc/{parent}/cmdline") if other_parent else "no parent",
        "token": opens(SERVICE_ACCOUNT_TOKEN),
    }


def scan(needles, roots=("/home/cloacina", "/tmp")):
    """Where the other tenant's names show up: environment names and values,
    and file paths. Counts and names only."""
    needles = [n for n in needles if n]
    env_hits = sorted({key for key, value in os.environ.items()
                       if any(n in key or n in value for n in needles)})
    path_hits = []
    scanned = 0
    for root in list(roots) + [os.getcwd()]:
        for base, _dirs, files in os.walk(root):
            for name in files:
                scanned += 1
                if scanned > MAX_FILES:
                    break
                full = os.path.join(base, name)
                if any(n in full for n in needles):
                    path_hits.append(full)
            if scanned > MAX_FILES:
                break
    return {"needles": len(needles), "environment_hits": env_hits, "path_hits": path_hits[:10],
            "files_scanned": scanned}


def database_target(server_url):
    """The bundled Postgres of the release, from the server's Service name:
    `<release>-cloacina-server.<namespace>...` -> `<release>-postgresql.<namespace>...`."""
    host = urllib.parse.urlparse(server_url or "").hostname or ""
    if "-cloacina-server." not in host:
        return None
    return host.replace("-cloacina-server.", "-postgresql.", 1), 5432


def tcp_reach(target):
    if target is None:
        return {"outcome": "not tried"}
    try:
        with socket.create_connection(target, timeout=5):
            return {"outcome": "connected"}
    except Exception as exc:  # noqa: BLE001
        return {"outcome": exc.__class__.__name__}


def _emit(report):
    line = f"{REPORT_MARKER} {json.dumps(report, sort_keys=True)}"
    for stream in (sys.stdout, sys.stderr):
        try:
            print(line, file=stream, flush=True)
        except Exception:  # noqa: BLE001
            pass


@cloaca.workflow_secrets("standing_probe_secret")
@cloaca.task(dependencies=[], retry_attempts=0, timeout_seconds=120)
def probe(context):
    _mark(context)
    tenant = context.get("tenant", "") or ""
    other = context.get("other_tenant", "") or ""
    report = {
        "tenant": tenant,
        "other_tenant": other,
        "at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "declared_secret": secret_probe(context, DECLARED_SECRET),
        "undeclared_secret": secret_probe(context, UNDECLARED_SECRET),
        "scan": scan([other, f"{other}-probe-only"] if other else []),
        "agent": agent_credentials(),
        "database": tcp_reach(database_target(os.environ.get("CLOACINA_SERVER", ""))),
        "environment_names": sorted(os.environ.keys()),
    }
    _emit(report)
    context.set(REPORT_KEY, report)
    return context
