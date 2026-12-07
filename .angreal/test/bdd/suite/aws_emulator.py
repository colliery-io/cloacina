"""The AWS Emulator of the standing deployment (CLOACINA-T-1396), for the
tasks of the s3, glue, athena and iceberg providers.

One pod in the deployment's namespace, `standing-aws-emulator`, with two
containers:

- `emulator`: the image of `providers/aws-emulator/Dockerfile`, the one the
  provider tests use. It serves HTTPS only, on `127.0.0.1:9297`, with a
  certificate that it makes new each time it starts. It runs with
  `--auth off`, as in the provider tests: it does not check a credential. It
  keeps every bucket, object, database and table in memory.
- `relay`: this file, run with the Python of the agent image. An agent in
  another pod cannot follow a certificate that changes, so the relay takes
  plain TCP on port 9298 and sends each connection on to the emulator over
  TLS, with the emulator's `ca.pem` from a folder the two containers share.
  The members of the providers get `http://<service>:9298` as their endpoint.
  The relay writes one line for each connection that ends, with the bytes
  that went each way.

The s3 provider has no member that makes a bucket, and a new emulator has
none. So the relay also makes the bucket of each tenant, again every few
seconds: an emulator that started again has its buckets before the next run.
The Glue database and the tables are made by the workflow itself, in each
run.

The emulator is one AWS account with one Glue catalog. A tenant has its own
bucket and its own Glue database in it, and its own access key pair in the
Secret `cloacina-tenant-env`. The SDK signs each call with the pair; the
emulator does not check the signature.

This file imports the standard library only: the pod runs it as a script.
Nothing here talks to a cluster.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import http.client
import http.server
import re
import ssl
import sys
import threading
import time

NAME = "standing-aws-emulator"
LABELS = {"app.kubernetes.io/name": NAME}
# The emulator's own port, on the loopback address of the pod.
EMULATOR_PORT = 9297
# The relay's port: plain TCP, the port of the Service.
PORT = 9298
# The relay's own HTTP port, for the readiness probe.
HEALTH_PORT = 9299
# The uid of the emulator image. The relay runs with it too: the emulator
# writes `ca.pem` with mode 0600.
UID = 1000
HOME = "/home/emulator/.aws/emulator"
CA_FILE = f"{HOME}/{EMULATOR_PORT}/ca.pem"
# The emulator is checked in this region only.
REGION = "us-east-1"
IMAGE_NAME = "cloacina-aws-emulator"
# How often the relay makes the buckets again, in seconds.
BUCKET_SECONDS = 5

# The variable of a tenant that holds a credential.
CREDENTIALS = ("AWS_SECRET_ACCESS_KEY",)

TENANT = re.compile(r"^[a-z][a-z0-9_]*$")


def _tenant(tenant):
    if not TENANT.match(tenant or ""):
        raise ValueError(f"{tenant!r} is not a tenant name")
    return tenant


def bucket(tenant):
    """The bucket of a tenant. A bucket name allows no underscore."""
    return "standing-" + _tenant(tenant).replace("_", "-")


def database(tenant):
    """The Glue database of a tenant. A database name allows no hyphen."""
    return "standing_" + _tenant(tenant)


def access_key_id(tenant):
    return "standing-" + _tenant(tenant).replace("_", "-")


def host(namespace):
    return f"{NAME}.{namespace}.svc.cluster.local"


def endpoint(namespace):
    """What the members of the providers call: the relay, over plain HTTP."""
    return f"http://{host(namespace)}:{PORT}"


def tenant_env(tenant, namespace, credentials):
    """The variables the AWS SDK of a provider member reads on an agent of
    the tenant (the default credential chain), for the Secret
    `cloacina-tenant-env`."""
    return {
        "AWS_ENDPOINT_URL": endpoint(namespace),
        "AWS_REGION": REGION,
        "AWS_DEFAULT_REGION": REGION,
        "AWS_ACCESS_KEY_ID": access_key_id(tenant),
        "AWS_SECRET_ACCESS_KEY": credentials["AWS_SECRET_ACCESS_KEY"],
        # No instance metadata in the cluster: the chain must not wait for it.
        "AWS_EC2_METADATA_DISABLED": "true",
    }


def image_tag(dockerfile_text):
    """The tag of the emulator image: the pinned release and a digest of the
    Dockerfile. The same Dockerfile gives the same tag, so a bring-up builds
    the image one time and does not start the pod again."""
    version = re.search(r"^ARG EMULATOR_VERSION=(\S+)$", dockerfile_text, re.M)
    if version is None:
        raise ValueError("the emulator Dockerfile has no ARG EMULATOR_VERSION")
    digest = hashlib.sha256(dockerfile_text.encode("utf-8")).hexdigest()[:12]
    return f"{version.group(1)}-{digest}"


def manifests(namespace, emulator_image, relay_image, script_text, tenants, python="python3.11"):
    """The pod's ConfigMap (this file), its Deployment and its Service."""
    labels = dict(LABELS)
    buckets = ",".join(bucket(tenant) for tenant in sorted(tenants))
    # A changed script changes the pod template, so the pod starts again
    # with it. A new pod has an empty emulator.
    script = hashlib.sha256(script_text.encode("utf-8")).hexdigest()
    shared = {"name": "home", "mountPath": HOME}
    locked = {"allowPrivilegeEscalation": False, "capabilities": {"drop": ["ALL"]}}
    return [
        {"apiVersion": "v1", "kind": "ConfigMap",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "data": {"aws_emulator.py": script_text}},
        {"apiVersion": "apps/v1", "kind": "Deployment",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "spec": {
             "replicas": 1,
             # One emulator: its state is in its memory.
             "strategy": {"type": "Recreate"},
             "selector": {"matchLabels": labels},
             "template": {
                 "metadata": {"labels": labels, "annotations": {"relay-script-sha256": script}},
                 "spec": {
                     "securityContext": {"runAsNonRoot": True, "runAsUser": UID, "runAsGroup": UID,
                                         "fsGroup": UID,
                                         "seccompProfile": {"type": "RuntimeDefault"}},
                     "containers": [
                         {"name": "emulator",
                          "image": emulator_image,
                          "imagePullPolicy": "IfNotPresent",
                          # Loopback only: the relay is the one way in.
                          "args": ["--bind", "127.0.0.1", "--port", str(EMULATOR_PORT),
                                   "--auth", "off", "--telemetry", "off"],
                          "securityContext": dict(locked),
                          "resources": {"requests": {"cpu": "100m", "memory": "256Mi"},
                                        "limits": {"cpu": "1", "memory": "2Gi"}},
                          "volumeMounts": [dict(shared)]},
                         {"name": "relay",
                          "image": relay_image,
                          "imagePullPolicy": "IfNotPresent",
                          "command": [python, "/relay/aws_emulator.py", "--buckets", buckets],
                          "ports": [{"containerPort": PORT, "name": "aws"},
                                    {"containerPort": HEALTH_PORT, "name": "health"}],
                          # Ready when the emulator answers and has each bucket.
                          "readinessProbe": {"httpGet": {"path": "/health", "port": HEALTH_PORT},
                                             "periodSeconds": 5},
                          "securityContext": dict(locked, readOnlyRootFilesystem=True),
                          "resources": {"requests": {"cpu": "10m", "memory": "32Mi"},
                                        "limits": {"cpu": "500m", "memory": "128Mi"}},
                          "volumeMounts": [dict(shared, readOnly=True),
                                           {"name": "script", "mountPath": "/relay"}]},
                     ],
                     "volumes": [{"name": "home", "emptyDir": {"sizeLimit": "16Mi"}},
                                 {"name": "script", "configMap": {"name": NAME}}],
                 }}}},
        {"apiVersion": "v1", "kind": "Service",
         "metadata": {"name": NAME, "namespace": namespace, "labels": labels},
         "spec": {"selector": labels,
                  "ports": [{"port": PORT, "targetPort": PORT, "name": "aws"}]}},
    ]


# --- the relay (runs in the pod) -------------------------------------------------


def tls_context(ca_file=CA_FILE):
    """A context that trusts the certificate the emulator made at its last
    start. Read for each connection: the file changes when the emulator
    starts again."""
    return ssl.create_default_context(cafile=ca_file)


def bucket_request(name, day=None):
    """(method, path, headers) of the S3 call that makes a bucket. The
    emulator runs with authentication off and reads only the service name
    from the credential scope."""
    day = day or time.strftime("%Y%m%d", time.gmtime())
    return "PUT", f"/{name}", {
        "Authorization": (f"AWS4-HMAC-SHA256 Credential=standing-relay/{day}/{REGION}/s3/"
                          "aws4_request, SignedHeaders=host, Signature=0"),
        "X-Amz-Date": time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()),
        "Content-Length": "0",
    }


def bucket_made(status, body):
    """True when the answer says the bucket is there now."""
    return status == 200 or (status == 409 and (b"BucketAlreadyOwnedByYou" in body
                                                or b"BucketAlreadyExists" in body))


def ensure_buckets(names, connect):
    """Make each bucket; gives the names that are not there after it.
    `connect()` gives an `http.client` connection to the emulator."""
    missing = []
    for name in names:
        try:
            connection = connect()
            try:
                method, path, headers = bucket_request(name)
                connection.request(method, path, headers=headers)
                answer = connection.getresponse()
                if not bucket_made(answer.status, answer.read()):
                    missing.append(name)
            finally:
                connection.close()
        except (OSError, ssl.SSLError, http.client.HTTPException):
            missing.append(name)
    return missing


class State:
    """What the readiness probe reads: the buckets that are not there."""

    def __init__(self, names):
        self.lock = threading.Lock()
        self.missing = list(names)

    def set(self, missing):
        with self.lock:
            self.missing = list(missing)

    def ready(self):
        with self.lock:
            return not self.missing


async def _copy(reader, writer, count):
    """Copy bytes one way until the source ends. `count` is a list with one
    number: the bytes copied."""
    try:
        while True:
            data = await reader.read(65536)
            if not data:
                break
            count[0] += len(data)
            writer.write(data)
            await writer.drain()
    except (OSError, ssl.SSLError):
        pass


async def relay_one(reader, writer, upstream_address, context_of, log=None):
    """Send one client connection on to the emulator: over TLS with the
    context `context_of()` gives, or as it is when that gives None. When
    one side ends, both connections close."""
    sent, received = [0], [0]
    upstream_writer = None
    try:
        try:
            upstream_reader, upstream_writer = await asyncio.wait_for(
                asyncio.open_connection(upstream_address[0], upstream_address[1],
                                        ssl=context_of()), 10)
        except (OSError, ssl.SSLError, ValueError, asyncio.TimeoutError) as exc:
            if log:
                log(f"the emulator did not take a connection: {exc.__class__.__name__}: {exc}")
            return
        tasks = [asyncio.ensure_future(_copy(reader, upstream_writer, sent)),
                 asyncio.ensure_future(_copy(upstream_reader, writer, received))]
        _done, pending = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
    finally:
        for end in (writer, upstream_writer):
            if end is not None:
                end.close()
        if log:
            log(f"a connection ended: {sent[0]} bytes to the emulator, {received[0]} bytes back")


async def start_relay(listen, upstream_address, context_of, log=None):
    """Listen on `listen` (host, port) and relay each connection. Returns
    the `asyncio` server."""
    async def handle(reader, writer):
        await relay_one(reader, writer, upstream_address, context_of, log)

    return await asyncio.start_server(handle, listen[0], listen[1])


def serve_relay(listen, upstream_address, context_of, log=None):
    """Run the relay in a thread of its own. Returns (the port it listens
    on, a function that stops it)."""
    loop = asyncio.new_event_loop()
    started = threading.Event()
    made = {}

    def run():
        asyncio.set_event_loop(loop)
        try:
            made["server"] = loop.run_until_complete(
                start_relay(listen, upstream_address, context_of, log))
        except OSError as exc:
            made["error"] = exc
            started.set()
            return
        started.set()
        loop.run_forever()
        made["server"].close()
        loop.run_until_complete(made["server"].wait_closed())
        loop.close()

    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    started.wait()
    if "error" in made:
        raise made["error"]

    def stop():
        loop.call_soon_threadsafe(loop.stop)
        thread.join(5)

    return made["server"].sockets[0].getsockname()[1], stop


def serve_health(listen, state):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            ready = state.ready()
            body = b"ok\n" if ready else b"the emulator does not have each bucket\n"
            self.send_response(200 if ready else 503)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass

    server = http.server.ThreadingHTTPServer(listen, Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def main(argv=None):
    parser = argparse.ArgumentParser(
        prog="aws_emulator.py",
        description="Relay plain TCP to the AWS Emulator of this pod, and keep its buckets.")
    parser.add_argument("--host", default="0.0.0.0")  # noqa: S104
    parser.add_argument("--port", type=int, default=PORT)
    parser.add_argument("--health-port", type=int, default=HEALTH_PORT)
    parser.add_argument("--emulator-port", type=int, default=EMULATOR_PORT)
    parser.add_argument("--ca-file", default=CA_FILE)
    parser.add_argument("--buckets", default="", help="bucket names, with commas between them")
    args = parser.parse_args(argv)
    names = [name for name in args.buckets.split(",") if name]
    upstream = ("127.0.0.1", args.emulator_port)

    def context_of():
        return tls_context(args.ca_file)

    def connect():
        return http.client.HTTPSConnection(upstream[0], upstream[1], timeout=10,
                                           context=context_of())

    def log(line):
        print(line, file=sys.stderr, flush=True)

    state = State(names)
    serve_relay((args.host, args.port), upstream, context_of, log)
    serve_health((args.host, args.health_port), state)
    was_ready = None
    while True:
        missing = ensure_buckets(names, connect)
        state.set(missing)
        if (not missing) != was_ready:
            was_ready = not missing
            print("the emulator has each bucket" if was_ready
                  else f"buckets not there: {', '.join(missing)}", file=sys.stderr, flush=True)
        time.sleep(BUCKET_SECONDS)


if __name__ == "__main__":
    raise SystemExit(main())
