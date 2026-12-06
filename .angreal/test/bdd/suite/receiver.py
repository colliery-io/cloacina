"""The provider receiver of the behaviour suite (CLOACINA-T-1394).

The provider tasks of the standing workload (`standing-providers-py`) call
this program in place of a real service: the `request` member of the HTTP
provider, `post_message` of the Slack provider and `trigger_incident` of the
PagerDuty provider. It keeps each call it gets and serves them back; the
checker reads them through a port-forward.

    python3 receiver.py --port 8091 --out /data/calls.jsonl

- `POST /http/<run id>`: a call of the HTTP provider.
- `POST /slack/chat.postMessage`: a call of the Slack provider. The run id
  is the `text` of the message.
- `POST /pagerduty/v2/enqueue`: a call of the PagerDuty provider. The run id
  is the `dedup_key` of the event.
- `GET /calls?since=<unix seconds>`: `{"started_at": ..., "records": [...]}`.
- `GET /health`: 200.

A run id is `pv.<tenant>.<fire time in epoch seconds>` for a scheduled run.
On some fire times the receiver answers an error on purpose (`planned`), so
the checker can judge how each provider task is retried:

| Minute of the fire time | Call | Answer |
|---|---|---|
| 10 | the first HTTP call of the run | 503 |
| 25 | the first Slack call of the run | 429 with `Retry-After` |
| 40 | the first PagerDuty call of the run | 500 |
| 55 | each PagerDuty call of the run | 429 with `Retry-After` |

A run id of another form (`pv.<tenant>.m<number>`, a run by hand) gets no
planned error.

It keeps no credential: a call's record holds the first twelve hex digits of
the SHA-256 of the token or the routing key, or nothing when the call had
none.

It runs in the cluster, on the agent image (Python 3.11), standard library
only. `manifests()` gives its ConfigMap, Deployment and Service. It is not
part of the system under test: a receiver that is away is "cannot judge".
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NAME = "standing-receiver"
PORT = 8091
OUT = "/data/calls.jsonl"
PATH = "/calls"
MAX_BODY = 64 * 1024
# The most calls kept. Past it the older half goes: the checker reads the
# calls of the last three hours, some hundreds.
MAX_RECORDS = 20000

HTTP, SLACK, PAGERDUTY = "http", "slack", "pagerduty"
HTTP_PREFIX = "/http/"
SLACK_PATH = "/slack/chat.postMessage"
PAGERDUTY_PATH = "/pagerduty/v2/enqueue"

# `pv.<tenant>.<epoch>`: a scheduled run, named by its fire time.
RUN_ID = re.compile(r"^pv\.([a-z][a-z0-9_]*)\.(m?)(\d+)$")
PERIOD_SECONDS = 300
# The wait a planned 429 asks for, in seconds.
RETRY_AFTER_SECONDS = 5
# The text of a planned error's body. The rule `capacity.no_failure_while_full`
# reads "planned failure" in a task's error.
PLANNED_BODY = {"error": "planned failure of the standing receiver"}

# name -> (kind, minute of the fire time, status, only the first call)
FAULTS = {
    "http_503": (HTTP, 10, 503, True),
    "slack_429": (SLACK, 25, 429, True),
    "pagerduty_500": (PAGERDUTY, 40, 500, True),
    "pagerduty_429": (PAGERDUTY, 55, 429, False),
}


def parse_run(run):
    """(tenant, fire time in epoch seconds or None for a run by hand) of a
    run id, or (None, None) for another text."""
    match = RUN_ID.match(run or "")
    if not match:
        return None, None
    return match.group(1), (None if match.group(2) else int(match.group(3)))


def minute_of(epoch):
    """The minute of the hour of a fire time, to its five-minute slot."""
    return (int(epoch) // PERIOD_SECONDS) % (3600 // PERIOD_SECONDS) * (PERIOD_SECONDS // 60)


def planned(kind, run, earlier):
    """The planned error of a call: (its name, the status), or (None, None).
    `earlier` is the number of calls of this kind the run made before."""
    _tenant, fired = parse_run(run)
    if fired is None:
        return None, None
    for name, (fault_kind, minute, status, first_only) in sorted(FAULTS.items()):
        if fault_kind == kind and minute_of(fired) == minute and (earlier == 0 or not first_only):
            return name, status
    return None, None


def planned_names(kind, run):
    """The names of the planned errors a run meets on calls of `kind`."""
    _tenant, fired = parse_run(run)
    if fired is None:
        return []
    return sorted(name for name, (fault_kind, minute, _status, _first) in FAULTS.items()
                  if fault_kind == kind and minute_of(fired) == minute)


def digest(secret):
    """What a record keeps of a credential: never the value."""
    return hashlib.sha256(secret.encode("utf-8")).hexdigest()[:12] if secret else None


def bearer(headers):
    value = headers.get("Authorization") or ""
    return value[7:].strip() if value.lower().startswith("bearer ") else ""


def read_call(path, headers, raw):
    """(kind, run id, credential) of a POST, or (None, None, None) for a path
    that is not a provider's."""
    try:
        body = json.loads(raw.decode("utf-8")) if raw else {}
    except (UnicodeDecodeError, ValueError):
        body = {}
    if not isinstance(body, dict):
        body = {}
    if path.startswith(HTTP_PREFIX):
        return HTTP, path[len(HTTP_PREFIX):], bearer(headers)
    if path == SLACK_PATH:
        return SLACK, str(body.get("text") or ""), bearer(headers)
    if path == PAGERDUTY_PATH:
        return PAGERDUTY, str(body.get("dedup_key") or ""), str(body.get("routing_key") or "")
    return None, None, None


def answer_for(kind, run, received_at, call):
    """(status, body) of a call that gets no planned error, in the form each
    provider reads."""
    if kind == SLACK:
        return 200, {"ok": True, "channel": "C0STANDING", "ts": f"{received_at:.6f}"}
    if kind == PAGERDUTY:
        return 202, {"status": "success", "message": "Event processed", "dedup_key": run}
    return 200, {"ok": True, "run": run, "call": call}


class Store:
    """The calls received, in memory and in a file of JSON lines."""

    def __init__(self, path=None, limit=MAX_RECORDS):
        self.path = path
        self.limit = limit
        self.started_at = time.time()
        self.lock = threading.Lock()
        self.records = []
        if path and os.path.exists(path):
            with open(path, "r", encoding="utf-8") as handle:
                for line in handle:
                    try:
                        self.records.append(json.loads(line))
                    except ValueError:
                        continue

    def _rewrite(self):
        with open(self.path, "w", encoding="utf-8") as handle:
            for record in self.records:
                handle.write(json.dumps(record, sort_keys=True) + "\n")

    def take(self, path, headers, raw, now=None):
        """Keep one call and decide its answer: (status, headers, body)."""
        received_at = time.time() if now is None else now
        kind, run, credential = read_call(path, headers, raw)
        with self.lock:
            if kind is None:
                status, extra, body, fault, tenant = 404, {}, {"error": "not found"}, None, None
            else:
                tenant, _fired = parse_run(run)
                earlier = sum(1 for r in self.records if r.get("kind") == kind and r.get("run") == run)
                fault, status = planned(kind, run, earlier)
                if fault:
                    body = dict(PLANNED_BODY)
                    extra = {"Retry-After": str(RETRY_AFTER_SECONDS)} if status == 429 else {}
                else:
                    extra = {}
                    status, body = answer_for(kind, run, received_at, earlier + 1)
            record = {"received_at": received_at, "kind": kind or "unknown", "run": run,
                      "tenant": tenant, "path": path, "credential": digest(credential),
                      "answered": status, "fault": fault}
            self.records.append(record)
            if len(self.records) > self.limit:
                self.records = self.records[len(self.records) // 2:]
                if self.path:
                    self._rewrite()
            elif self.path:
                with open(self.path, "a", encoding="utf-8") as handle:
                    handle.write(json.dumps(record, sort_keys=True) + "\n")
        return status, extra, body

    def since(self, stamp):
        with self.lock:
            return [r for r in self.records if (r.get("received_at") or 0) >= stamp]


def read_body(stream, headers, limit=MAX_BODY):
    """The body of a request, or None past `limit`. A WASM member sends its
    body chunked, with no Content-Length; `http.server` does not decode it."""
    if (headers.get("Transfer-Encoding") or "").strip().lower() != "chunked":
        length = int(headers.get("Content-Length") or 0)
        return None if length > limit else stream.read(length)
    data = b""
    while True:
        size = int(stream.readline().split(b";", 1)[0].strip() or b"0", 16)
        if size == 0:
            # The trailer, to its empty line.
            while stream.readline().strip():
                pass
            return data
        if len(data) + size > limit:
            return None
        data += stream.read(size)
        stream.readline()


def handler_for(store):
    class Handler(BaseHTTPRequestHandler):
        def _answer(self, code, value, extra=None):
            data = json.dumps(value).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            for name, text in (extra or {}).items():
                self.send_header(name, text)
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):  # noqa: N802 - the name http.server calls
            raw = read_body(self.rfile, self.headers)
            if raw is None:
                self.close_connection = True
                self._answer(413, {"error": "too large"})
                return
            path = urllib.parse.urlparse(self.path).path
            status, extra, body = store.take(path, self.headers, raw)
            self._answer(status, body, extra)

        def do_GET(self):  # noqa: N802
            url = urllib.parse.urlparse(self.path)
            if url.path == "/health":
                self._answer(200, {"ok": True})
                return
            if url.path == PATH:
                query = urllib.parse.parse_qs(url.query)
                try:
                    since = float((query.get("since") or ["0"])[0])
                except ValueError:
                    since = 0.0
                self._answer(200, {"started_at": store.started_at, "records": store.since(since)})
                return
            self._answer(404, {"error": "not found"})

        def log_message(self, *_args):
            pass

    return Handler


def serve(store, host="0.0.0.0", port=PORT):  # noqa: S104 - a pod's own port
    server = ThreadingHTTPServer((host, port), handler_for(store))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server


def host(namespace):
    """`host:port` of the receiver, as a provider task names it."""
    return f"{NAME}.{namespace}.svc.cluster.local:{PORT}"


LABELS = {"app.kubernetes.io/name": NAME}


def manifests(namespace, image, script_text, python="python3.11"):
    """The receiver's ConfigMap (this file), Deployment and Service."""
    labels = dict(LABELS)
    # A changed script changes the pod template, so the pod starts again
    # with it.
    script = hashlib.sha256(script_text.encode("utf-8")).hexdigest()
    return [
        {"apiVersion": "v1", "kind": "ConfigMap",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "data": {"receiver.py": script_text}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "spec": {
             "replicas": 1,
             "selector": {"matchLabels": labels},
             "template": {
                 "metadata": {"labels": labels, "annotations": {"receiver-script-sha256": script}},
                 "spec": {
                     "securityContext": {"runAsNonRoot": True, "runAsUser": 10001,
                                         "seccompProfile": {"type": "RuntimeDefault"}},
                     "containers": [{
                         "name": "receiver",
                         "image": image,
                         "imagePullPolicy": "IfNotPresent",
                         "command": [python, "/receiver/receiver.py", "--port", str(PORT),
                                     "--out", OUT],
                         "ports": [{"containerPort": PORT, "name": "http"}],
                         "readinessProbe": {"httpGet": {"path": "/health", "port": PORT}},
                         "securityContext": {"allowPrivilegeEscalation": False,
                                             "readOnlyRootFilesystem": True,
                                             "capabilities": {"drop": ["ALL"]}},
                         "resources": {"requests": {"cpu": "10m", "memory": "32Mi"},
                                       "limits": {"cpu": "200m", "memory": "128Mi"}},
                         "volumeMounts": [{"name": "script", "mountPath": "/receiver"},
                                          {"name": "data", "mountPath": "/data"}],
                     }],
                     "volumes": [{"name": "script", "configMap": {"name": NAME}},
                                 {"name": "data", "emptyDir": {"sizeLimit": "64Mi"}}],
                 }}}},
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "spec": {"selector": labels, "ports": [{"port": PORT, "targetPort": PORT, "name": "http"}]}},
    ]


def main(argv=None):
    parser = argparse.ArgumentParser(prog="receiver.py",
                                     description="Keep the calls the provider tasks make.")
    parser.add_argument("--host", default="0.0.0.0")  # noqa: S104
    parser.add_argument("--port", type=int, default=PORT)
    parser.add_argument("--out", default=None, help="file of JSON lines that keeps the calls")
    args = parser.parse_args(argv)
    store = Store(args.out)
    server = serve(store, args.host, args.port)
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        server.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
