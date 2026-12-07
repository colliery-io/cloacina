"""The images of a standing bring-up, and the roll to them (CLOACINA-T-1293).

A bring-up tags its images with the commit it builds, reads the digest of
each image from the registry, and deploys `registry:5000/<name>:<tag>@<digest>`
for the server, the agents and the compilers. With `--chart-actuator` the
compiler image goes to the server's settings, and each build Job runs it;
a build Job's pod is not counted here (CLOACINA-T-1414). With the digest in the ref, a
new build changes each Deployment and the pods roll; the same build changes
nothing, and nothing restarts. When a Deployment already runs an image with the
same digest under another tag, its ref is kept, so a new commit with the same
image restarts nothing either.

After the roll the bring-up checks that every server and agent pod, and each
compiler pod of the suite's own (without `--chart-actuator`), runs the
pushed digest. A roll of pods that ran another image is planned: the
bring-up writes a window of the kind `roll` in the disturbance record, and the
checker tolerates it for every rule.

Standard library only, and Python 3.9: the checker reads `deployed.json`.
Nothing here acts until a function is called with a real runner or opener.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import time
import urllib.request

from . import disturb
from .engine import ROLL, format_time, parse_time

# The images a bring-up builds, by their name in the registry.
SERVER = "cloacina-server"
AGENT = "cloacina-agent"
COMPILER = "cloacina-compiler"
IMAGES = (SERVER, AGENT, COMPILER)

# The tag of a build with `--skip-build` and no `--tag`: the images are not
# built from this checkout, so they carry no commit.
DEFAULT_TAG = "bdd-standing"
# The namespaces of the tenants' agents and compilers.
TENANT_PREFIX = "cloacina-tenant-"
# The server's settings that name an image for the actuator.
IMAGE_ENV = ("CLOACINA_AGENT_IMAGE", "CLOACINA_TENANT_COMPILER_IMAGE")
# How long the pods may take to run the pushed images.
ROLL_TIMEOUT_SECONDS = 900
# After a roll ends, the time by which the system must be well again.
ROLL_SETTLE_SECONDS = 900
# How long a bring-up waits for a disturbance in hand to end.
LOCK_WAIT_SECONDS = 2700

# The manifest kinds a registry may hold for a pushed image: a Docker or OCI
# manifest, or a list or index of them (a push of the containerd image store).
MANIFEST_ACCEPT = ", ".join((
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.v2+json",
))

_DIGEST = re.compile(r"^sha256:[0-9a-f]{64}$")
_REVISION = re.compile(r"^[0-9a-f]{7,64}$")


class RolloutError(Exception):
    """The bring-up cannot go on: an image, a digest or a pod is wrong."""


# --- the tag ----------------------------------------------------------------


def commit_tag(revision, dirty):
    """The tag of a build: 12 hex characters of the commit, and `-dirty` when
    the tree has changes the commit does not hold."""
    revision = (revision or "").strip()
    if not _REVISION.match(revision):
        raise RolloutError(f"not a commit: {revision!r}")
    return revision[:12] + ("-dirty" if dirty else "")


def git_commit(root, run=subprocess.run):
    """(the commit of HEAD, whether the tree has changes) of a checkout."""
    head = run(["git", "-C", str(root), "rev-parse", "HEAD"],
               capture_output=True, text=True, check=True).stdout.strip()
    status = run(["git", "-C", str(root), "status", "--porcelain"],
                 capture_output=True, text=True, check=True).stdout
    return head, bool(status.strip())


def choose_tag(given, skip_build, revision, dirty):
    """`--tag` when given; the old fixed tag with `--skip-build` (the images
    are not built from this checkout); else the commit."""
    if given:
        return given
    if skip_build:
        return DEFAULT_TAG
    return commit_tag(revision, dirty)


# --- refs and digests -------------------------------------------------------


def parse_ref(ref):
    """(repository, tag, digest) of an image ref; "" for a part it lacks. A
    registry with a port (`registry:5000/x`) is not a tag."""
    text = (ref or "").strip()
    for prefix in ("docker-pullable://", "docker://"):
        if text.startswith(prefix):
            text = text[len(prefix):]
    base, _, digest = text.partition("@")
    slash = base.rfind("/")
    colon = base.rfind(":")
    if colon > slash:
        return base[:colon], base[colon + 1:], digest
    return base, "", digest


def split_ref(ref):
    """(repository, tag) for a chart's `image.repository` and `image.tag`.
    The tag keeps the digest (`<tag>@sha256:...`): the chart joins the two
    with `:`, which gives the ref back."""
    repository, tag, digest = parse_ref(ref)
    if not tag:
        raise RolloutError(f"the image ref {ref!r} has no tag")
    return repository, tag + (f"@{digest}" if digest else "")


def image_name(ref):
    """The last part of the repository: `cloacina-agent` of
    `registry:5000/cloacina-agent:x@sha256:...`."""
    return parse_ref(ref)[0].rsplit("/", 1)[-1]


def digest_of(ref):
    """The digest of a ref or of a pod's `imageID`; "" when it has none."""
    text = (ref or "").strip()
    if _DIGEST.match(text):
        return text
    digest = parse_ref(text)[2]
    return digest if _DIGEST.match(digest) else ""


def pinned_ref(registry, name, tag, digest):
    if not _DIGEST.match(digest or ""):
        raise RolloutError(f"not a digest: {digest!r}")
    return f"{registry}/{name}:{tag}@{digest}"


def registry_digest(registry_host, name, tag, opener=None):
    """The digest the registry gives for `name:tag` (`Docker-Content-Digest`
    of the manifest): what the cluster pulls."""
    url = f"http://{registry_host}/v2/{name}/manifests/{tag}"
    request = urllib.request.Request(url, method="HEAD")
    request.add_header("Accept", MANIFEST_ACCEPT)
    open_url = opener or urllib.request.urlopen
    try:
        with open_url(request, timeout=15) as answer:
            digest = answer.headers.get("Docker-Content-Digest") or ""
    except OSError as exc:
        raise RolloutError(f"the registry did not give the digest of {name}:{tag}: {exc}") from exc
    if not _DIGEST.match(digest):
        raise RolloutError(f"the registry gave no digest for {name}:{tag} ({digest!r})")
    return digest


def live_refs(deployments):
    """Every image ref the Deployments name: their containers, and the
    server's settings that name the agent and compiler images."""
    found = set()
    for deployment in deployments:
        template = (((deployment.get("spec") or {}).get("template") or {}).get("spec") or {})
        for container in template.get("containers") or []:
            if container.get("image"):
                found.add(container["image"])
            for env in container.get("env") or []:
                if env.get("name") in IMAGE_ENV and env.get("value"):
                    found.add(env["value"])
    return found


def choose_ref(new_ref, live):
    """`new_ref`, or a live ref of the same repository and digest: the same
    image under an older tag is not changed, so nothing restarts."""
    repository, _, digest = parse_ref(new_ref)
    for ref in sorted(live):
        other_repository, other_tag, other_digest = parse_ref(ref)
        if other_repository == repository and other_tag and other_digest == digest:
            return ref
    return new_ref


def image_updates(deployment, wanted):
    """The `container=ref` arguments of `kubectl set image` that bring a
    Deployment to `wanted` (image name -> ref). Empty when it runs them."""
    template = (((deployment.get("spec") or {}).get("template") or {}).get("spec") or {})
    changes = []
    for container in template.get("containers") or []:
        ref = wanted.get(image_name(container.get("image") or ""))
        if ref and container.get("image") != ref:
            changes.append(f"{container['name']}={ref}")
    return changes


# The prefix of the compiler Deployments the suite applies itself, one for each
# tenant, in the server namespace (`world.deploy_compiler`).
DRIVER_COMPILER_PREFIX = COMPILER + "-"


def driver_compilers(deployments, server_namespace):
    """The names of the compiler Deployments the suite applied itself: in the
    server namespace, named `cloacina-compiler-<tenant>`, and selecting the
    pods by `app: <name>`. With the server's actuator they are left from an
    older run: the actuator makes each tenant's compiler (CLOACINA-T-1326)."""
    found = []
    for deployment in deployments:
        meta = deployment.get("metadata") or {}
        name = meta.get("name") or ""
        if meta.get("namespace") != server_namespace or not name.startswith(DRIVER_COMPILER_PREFIX):
            continue
        selector = (((deployment.get("spec") or {}).get("selector") or {}).get("matchLabels") or {})
        if selector.get("app") == name:
            found.append(name)
    return sorted(found)


# --- the pods ---------------------------------------------------------------


def in_scope(namespace, server_namespace):
    return namespace == server_namespace or namespace.startswith(TENANT_PREFIX)


def _tracked(pod, server_namespace):
    """A pod of a ReplicaSet in the deployment's namespaces that is not going
    away. A pod a scenario starts by itself, or one that ended, is not."""
    meta = pod.get("metadata") or {}
    if not in_scope(meta.get("namespace") or "", server_namespace):
        return False
    if meta.get("deletionTimestamp"):
        return False
    if (pod.get("status") or {}).get("phase") in ("Succeeded", "Failed"):
        return False
    return any(owner.get("kind") == "ReplicaSet" for owner in meta.get("ownerReferences") or [])


def containers_of(pods, expected, server_namespace):
    """(pod, container, image name, running digest, ready) for each container
    of a tracked pod whose image is one of `expected` (name -> digest)."""
    found = []
    for pod in pods:
        if not _tracked(pod, server_namespace):
            continue
        meta = pod.get("metadata") or {}
        label = f"{meta.get('namespace')}/{meta.get('name')}"
        statuses = {s.get("name"): s for s in (pod.get("status") or {}).get("containerStatuses") or []}
        for container in (pod.get("spec") or {}).get("containers") or []:
            name = image_name(container.get("image") or "")
            if name not in expected:
                continue
            status = statuses.get(container.get("name")) or {}
            found.append((label, container.get("name"), name, digest_of(status.get("imageID")),
                          bool(status.get("ready"))))
    return found


def stale_pods(pods, expected, server_namespace):
    """The pods that run another image than `expected`: a roll will restart
    them. A pod that has not started yet is not stale."""
    return sorted({pod for pod, _, name, digest, _ in containers_of(pods, expected, server_namespace)
                   if digest and digest != expected[name]})


def judge(pods, expected, server_namespace):
    """(problems, counts): what is not on the pushed images yet, and how many
    containers of each image run it. At least one server pod must."""
    problems = []
    counts = {name: 0 for name in expected}
    for pod, container, name, digest, ready in containers_of(pods, expected, server_namespace):
        if digest != expected[name]:
            problems.append(f"{pod} ({container}) runs {digest or 'no image yet'}, "
                            f"not {name} {expected[name]}")
        elif not ready:
            problems.append(f"{pod} ({container}) runs {name} {digest} but is not ready")
        else:
            counts[name] += 1
    if SERVER in expected and counts.get(SERVER, 0) == 0:
        problems.append(f"no server pod runs {SERVER} {expected[SERVER]}")
    return problems, counts


def server_pods(pods, server_namespace):
    """The names of the tracked server pods."""
    return sorted(pod for pod, _, name, _, _ in containers_of(pods, {SERVER: ""}, server_namespace)
                  if name == SERVER)


def wait_for_images(read_pods, expected, server_namespace, timeout_s=ROLL_TIMEOUT_SECONDS,
                    clock=time.time, sleep=time.sleep, step_s=10):
    """Read the pods until every tracked one runs the pushed images, or the
    time is up. Returns (problems, counts) of the last reading."""
    deadline = clock() + timeout_s
    while True:
        pods = read_pods()
        if pods is None:
            problems, counts = ["the pods could not be read"], {}
        else:
            problems, counts = judge(pods, expected, server_namespace)
        if not problems or clock() >= deadline:
            return problems, counts
        sleep(step_s)


# --- the planned roll -------------------------------------------------------


class Roll:
    """A planned roll on the disturbance record: the record's window of the
    kind `roll`, and the disturbance lock, so no disturbance of the schedule
    starts while the pods roll."""

    def __init__(self, record, lock, clock=time.time, sleep=time.sleep):
        self.record = record
        self.lock = lock
        self.clock = clock
        self.sleep = sleep
        self.entry = None

    def begin(self, target, wait_s=LOCK_WAIT_SECONDS, **fields):
        deadline = self.clock() + wait_s
        while not self.lock.take(ROLL):
            if self.clock() >= deadline:
                raise RolloutError("a disturbance holds the disturbance lock; the roll did not start")
            self.sleep(15)
        # CLOACINA-T-1392: with the lock held no disturbance starts; wait for
        # the last one to settle, so the roll is judged on its own.
        while (busy := self.unsettled()):
            if self.clock() >= deadline:
                self.lock.release()
                raise RolloutError(f"the disturbance {busy} did not settle; the roll did not start")
            self.sleep(15)
        self.entry = self.record.open(ROLL, target, **fields)
        return self.entry

    def unsettled(self):
        """The id of a disturbance window that is open or still settling, or None."""
        now = self.clock()
        for entry in self.record.entries():
            if not entry.get("end"):
                return entry.get("id")
            settle = parse_time(entry.get("settle_until"))
            if settle is not None and settle > now:
                return entry.get("id")
        return None

    def end(self, outcome, **fields):
        if self.entry is None:
            return None
        try:
            return self.record.close(self.entry, outcome, ROLL_SETTLE_SECONDS, **fields)
        finally:
            self.entry = None
            self.lock.release()

    def after_the_fact(self, start, target, outcome, **fields):
        """A window for pods that restarted with no window open: from `start`
        (the upgrade) to now."""
        early = disturb.Record(self.record.path, self.record.log_path, clock=lambda: start)
        entry = early.open(ROLL, target, **fields)
        return self.record.close(entry, outcome, ROLL_SETTLE_SECONDS)


# --- what was deployed ------------------------------------------------------


def deployed_record(revision, dirty, tag, refs, digests, at):
    return {
        "commit": revision,
        "dirty": bool(dirty),
        "tag": tag,
        "refs": dict(refs),
        "digests": dict(digests),
        "at": format_time(at),
    }


def write_deployed(path, record):
    folder = os.path.dirname(path)
    if folder:
        os.makedirs(folder, exist_ok=True)
    temporary = path + ".tmp"
    with open(temporary, "w", encoding="utf-8") as handle:
        json.dump(record, handle, indent=1, sort_keys=True)
    os.replace(temporary, path)


def read_deployed(path):
    """The record of the last bring-up, or None."""
    try:
        with open(path, "r", encoding="utf-8") as handle:
            record = json.load(handle)
    except (OSError, ValueError):
        return None
    return record if isinstance(record, dict) else None


def describe(record):
    """One line naming the commit a report tested and its images."""
    if not record:
        return "tested commit: not recorded"
    commit = record.get("commit") or "not recorded"
    dirty = " with changes not committed" if record.get("dirty") else ""
    images = ", ".join(f"{name} {digest}" for name, digest in sorted((record.get("digests") or {}).items()))
    return f"tested commit: {commit}{dirty}; images: {images or 'not recorded'}"
