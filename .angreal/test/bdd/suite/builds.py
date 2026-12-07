"""What a step says about a build that failed (CLOACINA-T-1394).

The compiler keeps the output of the failed command in `build_error`. The
cause is in its last lines. A message that cuts the text by characters starts
in the middle of a line, and a reader who sees only the first line of the
message sees a fragment. So the message starts with the line that names the
error, and then gives the last whole lines.

It also holds what the standing deployment needs of the build Jobs
(COLLIERY-I-0705, CLOACINA-T-1414): its values of `fleet.compiler`, and what
the bring-up and the checker read of the Jobs, the old compiler Deployments
and the compiler pods.
"""

from __future__ import annotations

import time

from . import workload

# The last lines of a build error that a message shows.
TAIL_LINES = 40
# No line of the message is longer than this: the start of a long line stays.
LINE_LIMIT = 400
# cargo's closing lines: they say that there was an error, not which one.
_CLOSING = ("error: could not compile", "error: aborting due to", "error: build failed")


def _is_error(line):
    return line.startswith("error") and not line.startswith(_CLOSING)


def error_text(build_error, lines=TAIL_LINES):
    """The text of a `build_error` for a failure message: first the last line
    that names an error, then the last `lines` whole lines of the text."""
    if build_error is None or not str(build_error).strip():
        return "the build record has no build_error"
    kept = [line.rstrip()[:LINE_LIMIT] for line in str(build_error).splitlines() if line.strip()]
    stripped = [line.lstrip() for line in kept]
    named = [line for line in stripped if _is_error(line)]
    summary = named[-1] if named else stripped[-1]
    tail = kept[-lines:]
    if len(tail) == 1 and tail[0].lstrip() == summary:
        return summary
    left_out = len(kept) - len(tail)
    head = f"{summary}\nthe last {len(tail)} lines of the build error"
    if left_out:
        head += f" ({left_out} more lines before them are in the build record)"
    return head + ":\n" + "\n".join(tail)


# --- build Jobs (COLLIERY-I-0705, CLOACINA-T-1414) ---------------------------
#
# A package build runs as a Kubernetes Job `cloacina-build-<id>` in the
# tenant's namespace. The server starts it in its fleet tick, under the cap of
# 4 for each tenant and `fleet.compiler.maxBuilds` in all, and deletes it when
# it has read its end. No compiler pod runs between builds. At its first tick
# as leader, a server of this kind deletes the Deployment `cloacina-compiler`
# that an older server ran in each tenant namespace.

# The settings of the long-running tenant compiler that the build Jobs
# removed. A values file that still sets one of them is from before.
REMOVED_VALUES = ("cooldownSeconds", "pollIntervalMs", "cacheClaim")
# The line of the publishing chapter's values that ends the block of
# `fleet.compiler` with `--chart-actuator` (`publish._server_values_with_fleet`).
COMPILER_BLOCK_END = "    egress: all\n"
# How long the bring-up waits for the server to delete the old compiler
# Deployments: the first fleet tick of the new leader, and the end of the
# deleted pods.
OLD_COMPILERS_WAIT_SECONDS = 300
# A `building` row is heartbeated by its Job each 10 s
# (`build_claimed_at`), and the server ends a row with no Job on its next
# tick. A row with no heartbeat for this long is stuck.
STUCK_BUILDING_SECONDS = 600
# A row that waits on a cap must start in time. Each build before it takes at
# most the build time limit; with one build at a time, a row waits behind the
# rows of the other tenants. Three builds of the limit is a generous bound
# for the small packages that the self-driving workflow publishes.
WAIT_LIMIT_SECONDS = 3 * workload.COMPILER_BUILD_TIMEOUT_S


def compiler_values():
    """The lines that the standing deployment adds to `fleet.compiler`: the
    build time limit, the address space limit and the cluster cap. The cache
    stays the chart's default (`volume`), and the memory of a build Job stays
    the chart's default (request 4Gi, limit 6Gi)."""
    return (f"    buildTimeoutSeconds: {workload.COMPILER_BUILD_TIMEOUT_S}\n"
            f"    buildRlimitMem: {workload.COMPILER_BUILD_RLIMIT_MEM}\n"
            f"    maxBuilds: {workload.COMPILER_MAX_BUILDS}\n")


def with_compiler_values(base):
    """The publishing chapter's values with the standing lines added to the
    block of `fleet.compiler`. Fails when the block is not there, or when the
    values set a setting that the build Jobs removed."""
    if COMPILER_BLOCK_END not in base:
        raise AssertionError("the publishing values changed: the end of fleet.compiler "
                             f"({COMPILER_BLOCK_END.strip()!r}) not found")
    old = [name for name in REMOVED_VALUES if f"{name}:" in base]
    if old:
        raise AssertionError("the publishing values set settings of the long-running "
                             f"compiler: {', '.join(old)}")
    return base.replace(COMPILER_BLOCK_END, COMPILER_BLOCK_END + compiler_values(), 1)


# The label of a compiler pod: a build Job's, or an older server's
# long-running compiler's.
COMPILER_SELECTOR = "app.kubernetes.io/name=cloacina-compiler"
# The label of a build Job (`actuator::compiler::LABEL_BUILD`).
JOB_LABEL = "cloacina.build"
# The namespaces of the tenants (`workload.agent_namespace`).
TENANT_PREFIX = "cloacina-tenant-"


def _meta(item):
    return item.get("metadata") or {}


def _in_tenant(item):
    return (_meta(item).get("namespace") or "").startswith(TENANT_PREFIX)


def old_compilers(deployments):
    """`namespace/name` of each Deployment `cloacina-compiler` in a tenant
    namespace: the long-running compiler of an older server."""
    return sorted(f"{_meta(d).get('namespace')}/{_meta(d).get('name')}" for d in deployments
                  if _in_tenant(d) and _meta(d).get("name") == workload.OLD_COMPILER_DEPLOYMENT)


def _owner_kinds(item):
    return {owner.get("kind") for owner in _meta(item).get("ownerReferences") or []}


def idle_compiler_pods(pods):
    """`namespace/name` of each compiler pod in a tenant namespace that no
    Job owns and that is not going away: a compiler that runs between
    builds. `pods` are the pods with the label of the compiler."""
    found = []
    for pod in pods:
        meta = _meta(pod)
        if not _in_tenant(pod) or meta.get("deletionTimestamp"):
            continue
        if (pod.get("status") or {}).get("phase") in ("Succeeded", "Failed"):
            continue
        if "Job" in _owner_kinds(pod):
            continue
        found.append(f"{meta.get('namespace')}/{meta.get('name')}")
    return sorted(found)


def live_build_jobs(jobs):
    """`namespace/name` of each build Job in a tenant namespace that has not
    ended: no `Complete` or `Failed` condition. The server counts these for
    its caps."""
    found = []
    for job in jobs:
        meta = _meta(job)
        if not _in_tenant(job) or not (meta.get("name") or "").startswith(workload.BUILD_JOB_PREFIX):
            continue
        conditions = (job.get("status") or {}).get("conditions") or []
        ended = any(c.get("type") in ("Complete", "Failed") and c.get("status") == "True"
                    for c in conditions)
        if not ended:
            found.append(f"{meta.get('namespace')}/{meta.get('name')}")
    return sorted(found)


def wait_for_no_old_compilers(read_deployments, read_pods, timeout_s=OLD_COMPILERS_WAIT_SECONDS,
                              clock=None, sleep=None, step_s=10):
    """Read until no tenant namespace has the Deployment of an older
    compiler, and no compiler pod runs outside a Job. Returns the problems of
    the last reading (empty when none is left)."""
    clock = clock or time.time
    sleep = sleep or time.sleep
    deadline = clock() + timeout_s
    while True:
        deployments, pods = read_deployments(), read_pods()
        if deployments is None or pods is None:
            problems = ["the Deployments or the pods could not be read"]
        else:
            problems = ([f"{name}: a compiler Deployment of an older server"
                         for name in old_compilers(deployments)]
                        + [f"{name}: a compiler pod that no Job owns"
                           for name in idle_compiler_pods(pods)])
        if not problems or clock() >= deadline:
            return problems
        sleep(step_s)
