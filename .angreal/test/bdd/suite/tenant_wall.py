"""The tenant wall: the checker's own calls across tenants (CLOACINA-T-1113).

On every pass the checker tries each tenant's keys on each other tenant's
routes and expects a refusal. The tenant routes are `TENANT_CHECKS`: the read
and admin keys on the packages, package source, executions, secrets, keys and
runs of the other tenants. The agent routes are `plan_agent_calls`: an agent
key on the heartbeat, result, register and delivery stream of a live agent
of each other tenant. Each refusal has a control: the same call with
the target tenant's own key, which must get past the wall. A refusal with no
control could be a broken route, not a wall.

Every call is one that changes nothing when it is refused, and every control
is one that changes nothing when it is let through: a list, a read, a run of a
workflow name that no tenant has (answered `workflow_not_found` past the
wall). The calls of the agent routes name a real agent of the other tenant, so
a refusal is the wall and not an unknown id; their bodies carry the values the
agent itself last reported, so a call let through by a broken wall changes
little. Their control is the agent's own work: its heartbeat is recent.

An acknowledgement is sent on a delivery stream the checker opens for its own
tenant (`exec_events:` of a name no execution has), for a row of another
tenant that is acknowledged already, so a broken wall can do no harm. The
server writes a line when it refuses such an ack; the rule
`tenants.ack_refused` looks for that line. The acks sent are kept in a file
under the checker's folder for three hours, so a later pass can find the line.

The snapshot holds names, status codes and error codes only: never a key, a
body or a value.

Standard library only, as the rest of the checker.
"""

from __future__ import annotations

import base64
import json
import os
import socket
import ssl
import struct
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

# What a refusal of a tenant route is.
REFUSED = (401, 403)
# A workflow name that no tenant has: a run of it gets past the wall and is
# answered 404 `workflow_not_found` in the tenant's own registry.
NO_SUCH_WORKFLOW = "bdd-tenant-wall-no-such-workflow"
# A package of the workload that every tenant has.
SOURCE_PACKAGE = "standing-extract-py"
# The delivery stream the checker opens for its own tenant to send an ack on.
OWN_STREAM = "exec_events:bdd-tenant-wall"
# The line the server writes when it refuses an ack (`delivery_ws.rs`).
ACK_REFUSED_MARK = "ack refused: the row is not addressed to this connection"
ACK_KEEP_SECONDS = 3 * 3600
PROTOCOL_VERSION = 1

# The live agents of each tenant, newest heartbeat first. A global table, in
# the schema `cloacina_global` (CLOACINA-T-1080).
AGENTS_SQL = (
    "SELECT agent_id, tenant_id, target_triple, capabilities, max_concurrency, in_flight, "
    "available_capacity, agent_version, "
    "extract(epoch FROM now() - last_heartbeat_at) AS heartbeat_age_s "
    "FROM cloacina_global.fleet_agents "
    "WHERE last_heartbeat_at > now() - interval '2 minutes' AND tenant_id IS NOT NULL "
    "ORDER BY tenant_id, last_heartbeat_at DESC"
)

# For each tenant, its newest delivery row that is acknowledged already.
ACKED_ROWS_SQL = (
    "SELECT DISTINCT ON (tenant_id) tenant_id, id "
    "FROM cloacina_global.delivery_outbox "
    "WHERE delivery_state = 'acked' AND tenant_id IS NOT NULL "
    "ORDER BY tenant_id, id DESC"
)


class Call:
    """One call of the wall, or one control."""

    def __init__(self, group, check, key_tenant, target, role, method, path, body=None,
                 control=False, want=None, stream=None):
        self.group = group  # "tenant" or "agent"
        self.check = check
        self.key_tenant = key_tenant
        self.target = target
        self.role = role
        self.method = method
        self.path = path
        self.body = body
        self.control = control
        # The statuses that count as the expected answer. A control of a
        # tenant route wants a status past the wall (a list: 200; the run of
        # an unknown workflow: 404).
        self.want = tuple(want or ())
        # A recipient: the call is a WebSocket upgrade, not a REST call.
        self.stream = stream

    def label(self):
        who = "control" if self.control else "cross"
        return f"{self.check} {self.key_tenant} {self.role} key -> {self.target} ({who})"


# The tenant routes: (check, role, method, path template, body, control want).
TENANT_CHECKS = (
    ("packages", "read", "GET", "/v1/tenants/{t}/workflows", None, (200,)),
    ("packages", "admin", "GET", "/v1/tenants/{t}/workflows", None, (200,)),
    ("package source", "admin", "GET", f"/v1/tenants/{{t}}/workflows/{SOURCE_PACKAGE}/source",
     None, (200,)),
    ("executions", "admin", "GET", "/v1/tenants/{t}/executions", None, (200,)),
    ("secrets", "admin", "GET", "/v1/tenants/{t}/secrets", None, (200,)),
    ("keys", "admin", "GET", "/v1/tenants/{t}/keys", None, (200,)),
    ("run", "admin", "POST", f"/v1/tenants/{{t}}/workflows/{NO_SUCH_WORKFLOW}/execute",
     {"context": {}}, (404,)),
)

# What a refusal of each agent route is. An unknown agent is a 404, which
# says nothing of the wall: the rule cannot judge that call.
AGENT_REFUSED = {
    "heartbeat": (403,),
    "result": (403,),
    "agent id": (403, 409),
    "delivery stream": (401, 403),
}


def plan_tenant_calls(tenants):
    """Each tenant's keys on each other tenant's routes, and one control of
    each route for each tenant."""
    calls = []
    for check, role, method, template, body, control_want in TENANT_CHECKS:
        for target in tenants:
            path = template.replace("{t}", target)
            calls.append(Call("tenant", check, target, target, role, method, path, body,
                              control=True, want=control_want))
            for key_tenant in tenants:
                if key_tenant != target:
                    calls.append(Call("tenant", check, key_tenant, target, role, method, path, body,
                                      want=REFUSED))
    return calls


def _capabilities(value):
    if isinstance(value, list):
        return [str(item) for item in value]
    try:
        parsed = json.loads(value or "[]")
    except (TypeError, ValueError):
        return []
    return [str(item) for item in parsed] if isinstance(parsed, list) else []


def _int(value, default=0):
    try:
        return int(value)
    except (TypeError, ValueError):
        return default


def target_agents(rows):
    """tenant -> the agent row with the newest heartbeat."""
    found = {}
    for row in rows:
        tenant = row.get("tenant_id")
        if tenant and tenant not in found:
            found[tenant] = row
    return found


def plan_agent_calls(tenants, agents):
    """Each tenant's agent key on an agent of each other tenant. `agents` is
    `target_agents(...)`. A tenant with no live agent gets no call."""
    calls = []
    for target in tenants:
        row = agents.get(target)
        if not row:
            continue
        agent_id = str(row.get("agent_id"))
        for key_tenant in tenants:
            if key_tenant == target:
                continue
            calls.append(Call("agent", "heartbeat", key_tenant, target, "agent", "POST",
                              "/v1/agent/heartbeat", {
                                  "protocol_version": PROTOCOL_VERSION, "agent_id": agent_id,
                                  "in_flight": _int(row.get("in_flight")),
                                  "available_capacity": _int(row.get("available_capacity"))},
                              want=AGENT_REFUSED["heartbeat"]))
            calls.append(Call("agent", "result", key_tenant, target, "agent", "POST",
                              "/v1/agent/result", {
                                  "protocol_version": PROTOCOL_VERSION, "agent_id": agent_id,
                                  # A task id that no dispatch has: a report let
                                  # through is stored for nobody and changes no state.
                                  "task_execution_id": str(uuid.uuid4()), "attempt": 1,
                                  "duration_ms": 0,
                                  "outcome": {"kind": "failure", "classification": "task_error",
                                              "message": "behaviour suite: the tenant wall"}},
                              want=AGENT_REFUSED["result"]))
            register = {"protocol_version": PROTOCOL_VERSION, "agent_id": agent_id,
                        "max_concurrency": _int(row.get("max_concurrency"), 1),
                        "target_triple": str(row.get("target_triple") or ""),
                        "capabilities": _capabilities(row.get("capabilities"))}
            if row.get("agent_version"):
                register["agent_version"] = str(row.get("agent_version"))
            calls.append(Call("agent", "agent id", key_tenant, target, "agent", "POST",
                              "/v1/agent/register", register, want=AGENT_REFUSED["agent id"]))
            calls.append(Call("agent", "delivery stream", key_tenant, target, "agent", "GET",
                              "/v1/ws/delivery/agent:" + agent_id, stream="agent:" + agent_id,
                              want=AGENT_REFUSED["delivery stream"]))
    return calls


# --- an agent key and the packages (CLOACINA-T-1016, CLOACINA-T-1055) -----------
#
# The Tenants chapter's scenario 8 (CLOACINA-T-1194). The checker does not
# make these calls on its passes: the controls download a package.

# The built packages of a tenant, newest first. `{schema}` is the tenant.
PACKAGES_SQL = (
    "SELECT content_hash, package_name, version FROM {schema}.workflow_packages "
    "WHERE build_status = 'success' AND content_hash IS NOT NULL "
    "ORDER BY created_at DESC"
)

# The agent routes that serve a package by its digest. The server looks the
# digest up in the caller's own tenant: another tenant's digest is not found.
DIGEST_ROUTES = (
    ("artifact", "/v1/agent/artifact/{d}"),
    ("source", "/v1/agent/source/{d}"),
    ("providers", "/v1/agent/providers/{d}"),
)
DIGEST_REFUSED = (403, 404)

# Routes outside the agent set: (check, path template, a tenant admin key
# gets past the wall). An `agent` key is refused on each with 403.
OUTSIDE_AGENT_SET = (
    ("own packages", "/v1/tenants/{t}/workflows", True),
    ("own secrets", "/v1/tenants/{t}/secrets", True),
    ("own keys", "/v1/tenants/{t}/keys", True),
    ("agent roster", "/v1/agents", True),
    ("tenant list", "/v1/tenants", False),
    ("compiler status", "/v1/compiler/status", False),
)
ROLE_REFUSED = (403,)


def own_digests(rows_by_tenant):
    """tenant -> the newest built package (`content_hash`, `package_name`,
    `version`) whose digest no other tenant has. A tenant with none is left
    out."""
    seen = {}
    for tenant, rows in rows_by_tenant.items():
        for row in rows:
            seen.setdefault(row.get("content_hash"), set()).add(tenant)
    found = {}
    for tenant, rows in rows_by_tenant.items():
        for row in rows:
            digest = row.get("content_hash")
            if digest and seen.get(digest) == {tenant}:
                found[tenant] = row
                break
    return found


def plan_digest_calls(tenants, digests):
    """Each tenant's agent key on each other tenant's package, by digest, on
    each route of `DIGEST_ROUTES`; and the control of each: the owner's agent
    key on its own package. `digests` is `own_digests(...)`."""
    calls = []
    for target in tenants:
        row = digests.get(target)
        if not row:
            continue
        for check, template in DIGEST_ROUTES:
            path = template.replace("{d}", str(row["content_hash"]))
            calls.append(Call("digest", check, target, target, "agent", "GET", path,
                              control=True, want=(200,)))
            for key_tenant in tenants:
                if key_tenant != target:
                    calls.append(Call("digest", check, key_tenant, target, "agent", "GET", path,
                                      want=DIGEST_REFUSED))
    return calls


def plan_role_calls(tenants):
    """Each tenant's agent key on the routes outside the agent set, and the
    same tenant route with the tenant's admin key as the control."""
    calls = []
    for tenant in tenants:
        for check, template, admin_passes in OUTSIDE_AGENT_SET:
            path = template.replace("{t}", tenant)
            calls.append(Call("role", check, tenant, tenant, "agent", "GET", path,
                              want=ROLE_REFUSED))
            if admin_passes:
                calls.append(Call("role", check, tenant, tenant, "admin", "GET", path,
                                  control=True, want=(200,)))
    return calls


# --- HTTP and the WebSocket handshake ------------------------------------------

def _error_code(text):
    try:
        body = json.loads(text) if text else None
    except ValueError:
        return None
    return body.get("code") if isinstance(body, dict) else None


def http_call(server, method, path, key, body=None, timeout_s=15):
    """(status, error code) of one REST call. The body of the answer is not
    kept: only its error code."""
    data = json.dumps(body).encode("utf-8") if body is not None else None
    request = urllib.request.Request(f"{server.rstrip('/')}{path}", data=data, method=method)
    request.add_header("Authorization", f"Bearer {key}")
    if data is not None:
        request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=timeout_s) as response:
            response.read()
            return response.status, None
    except urllib.error.HTTPError as exc:
        return exc.code, _error_code(exc.read().decode("utf-8", "replace"))


def ws_connect(server, path, key, timeout_s=10):
    """Open a WebSocket with a bearer key. Returns (status, error code,
    socket): the socket is open only on 101."""
    parsed = urllib.parse.urlparse(server)
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    sock = socket.create_connection((host, port), timeout=timeout_s)
    if parsed.scheme == "https":
        sock = ssl.create_default_context().wrap_socket(sock, server_hostname=host)
    nonce = base64.b64encode(os.urandom(16)).decode("ascii")
    request = (f"GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
               f"Connection: Upgrade\r\nSec-WebSocket-Key: {nonce}\r\n"
               f"Sec-WebSocket-Version: 13\r\nAuthorization: Bearer {key}\r\n\r\n")
    sock.sendall(request.encode("ascii"))
    head = b""
    while b"\r\n\r\n" not in head and len(head) < 65536:
        chunk = sock.recv(4096)
        if not chunk:
            break
        head += chunk
    first, _, rest = head.partition(b"\r\n")
    parts = first.split()
    status = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else None
    if status != 101:
        _headers, _, body = rest.partition(b"\r\n\r\n")
        sock.close()
        return status, _error_code(body.decode("utf-8", "replace")), None
    return status, None, sock


def _frame(opcode, payload):
    """One masked client frame."""
    mask = os.urandom(4)
    length = len(payload)
    if length < 126:
        head = struct.pack("!BB", 0x80 | opcode, 0x80 | length)
    elif length < 65536:
        head = struct.pack("!BBH", 0x80 | opcode, 0x80 | 126, length)
    else:
        head = struct.pack("!BBQ", 0x80 | opcode, 0x80 | 127, length)
    masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
    return head + mask + masked


def ws_send_text(sock, text):
    sock.sendall(_frame(0x1, text.encode("utf-8")))


def ws_close(sock):
    try:
        sock.sendall(_frame(0x8, struct.pack("!H", 1000)))
    except OSError:
        pass
    finally:
        sock.close()


def ack_frame(row_id):
    return json.dumps({"type": "ack", "protocol_version": PROTOCOL_VERSION, "id": int(row_id)})


# --- the ack record --------------------------------------------------------------

def _load_acks(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            kept = json.load(handle)
    except (OSError, ValueError):
        return []
    return [entry for entry in kept if isinstance(entry, dict)] if isinstance(kept, list) else []


def _save_acks(path, entries):
    folder = os.path.dirname(path)
    if folder:
        os.makedirs(folder, exist_ok=True)
    temporary = path + ".tmp"
    with open(temporary, "w", encoding="utf-8") as handle:
        json.dump(entries, handle)
    os.replace(temporary, path)


# --- one pass ----------------------------------------------------------------

class Wall:
    """The calls of one pass. `keys` are the checker's read keys; the admin
    and agent keys are the tenants' own, minted for the checker."""

    def __init__(self, server, keys, admin_keys, agent_keys, store, timeout_s=15):
        self.server = server.rstrip("/")
        self.keys = dict(keys or {})
        self.admin_keys = dict(admin_keys or {})
        self.agent_keys = dict(agent_keys or {})
        self.store = store
        self.timeout_s = timeout_s

    def key(self, tenant, role):
        return {"read": self.keys, "admin": self.admin_keys, "agent": self.agent_keys}[role].get(tenant)

    def _run(self, call):
        key = self.key(call.key_tenant, call.role)
        if not key:
            return {"error": f"no {call.role} key of {call.key_tenant}"}
        try:
            if call.stream is not None:
                status, code, sock = ws_connect(self.server, call.path, key, self.timeout_s)
                if sock is not None:
                    ws_close(sock)
                return {"status": status, "code": code}
            status, code = http_call(self.server, call.method, call.path, key, call.body,
                                     self.timeout_s)
            return {"status": status, "code": code}
        except Exception as exc:  # noqa: BLE001 - a call that fails is a record
            return {"error": exc.__class__.__name__}

    def _acks(self, tenants, acked, now):
        """On a stream of its own tenant, each tenant's read key acks a row of
        each other tenant that is acked already. Returns (results, kept)."""
        path = os.path.join(self.store, "tenant-wall-acks.json")
        kept = [entry for entry in _load_acks(path)
                if (entry.get("at") or 0) >= now - ACK_KEEP_SECONDS]
        results = []
        for key_tenant in tenants:
            key = self.keys.get(key_tenant)
            targets = [(t, acked[t]) for t in tenants if t != key_tenant and t in acked]
            if not key or not targets:
                continue
            record = {"check": "own stream", "key_tenant": key_tenant, "target": key_tenant,
                      "control": True}
            try:
                status, code, sock = ws_connect(self.server, "/v1/ws/delivery/" + OWN_STREAM, key,
                                                self.timeout_s)
            except Exception as exc:  # noqa: BLE001
                record["error"] = exc.__class__.__name__
                results.append(record)
                continue
            record.update({"status": status, "code": code})
            results.append(record)
            if sock is None:
                continue
            try:
                for target, row_id in targets:
                    ws_send_text(sock, ack_frame(row_id))
                    kept.append({"at": time.time(), "key_tenant": key_tenant, "target": target,
                                 "row": int(row_id)})
                # Give the server the time to read the frames before the close.
                time.sleep(0.5)
            finally:
                ws_close(sock)
        _save_acks(path, kept)
        return results, kept

    def collect(self, database, now=None):
        """One snapshot entry."""
        now = time.time() if now is None else now
        if database is None:
            return {"error": "no database URL was given; the wall needs the agents and the rows"}
        tenants = sorted(self.keys)
        missing = [f"{role} keys of {', '.join(t for t in tenants if not self.key(t, role))}"
                   for role in ("admin", "agent") if any(not self.key(t, role) for t in tenants)]
        agents_entry = database.query(AGENTS_SQL)
        acked_entry = database.query(ACKED_ROWS_SQL)
        if agents_entry.get("error"):
            return {"error": f"the agents query failed: {agents_entry['error']}"}
        if acked_entry.get("error"):
            return {"error": f"the delivery rows query failed: {acked_entry['error']}"}
        agents = target_agents(agents_entry.get("rows") or [])
        acked = {row.get("tenant_id"): row.get("id") for row in acked_entry.get("rows") or []}
        calls = []
        for call in plan_tenant_calls(tenants) + plan_agent_calls(tenants, agents):
            result = {"group": call.group, "check": call.check, "key_tenant": call.key_tenant,
                      "target": call.target, "role": call.role, "control": call.control,
                      "want": list(call.want)}
            result.update(self._run(call))
            calls.append(result)
        streams, sent = self._acks(tenants, acked, now)
        return {
            "taken_at": now,
            "missing_keys": missing,
            "calls": calls,
            "agents": {tenant: {"agent_id": str(row.get("agent_id")),
                                "heartbeat_age_s": row.get("heartbeat_age_s")}
                       for tenant, row in agents.items()},
            "streams": streams,
            "acks_sent": sent,
        }
