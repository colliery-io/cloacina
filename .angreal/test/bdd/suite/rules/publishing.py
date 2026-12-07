"""Rules of the Publish row (CLOACINA-T-1026, CLOACINA-T-1108).

The self-driving workflow of each tenant publishes new versions of two
packages, sometimes with a build error, and sometimes goes back a version. It
records each of those actions. These rules compare that record with what the
server says about the packages now: the versions list of each package, read
with the tenant's own key.

The scenarios of `features/publishing/` judge the same promises once, step by
step. These rules judge them on every pass, for every tenant.

Three rules judge the build Jobs (COLLIERY-I-0705, CLOACINA-T-1414): what the
cluster shows of the builds (`sources.Builds`), the build rows of each tenant,
and the server's log line when a build waits on the cluster cap.
"""

from __future__ import annotations

import re

from .. import builds, workload
from ..engine import broken, format_time, holds, parse_time, unknown
from . import _shared

CHAPTER = "publishing"

# A step back takes effect at once; give the server a minute.
STEP_BACK_SETTLE_SECONDS = 60

# The build rows of a tenant: each row that waits or builds, and each row of
# the last six hours. No package bytes.
BUILD_ROWS_SQL = (
    "SELECT id, package_name, version, build_status, build_error, build_claimed_at, "
    "superseded, created_at FROM {schema}.workflow_packages "
    "WHERE build_status IN ('pending', 'building') "
    "OR created_at > now() - interval '6 hours' "
    "ORDER BY created_at"
)
# The start of the reason the server writes on a row whose build Job ended
# without a result (`BuildPass::end_build`).
JOB_FAILURE = "the build Job"
# The reason on a row that the server put back to `pending` because it had
# no build (`release_build`).
PUT_BACK = "(reset: its build ended with no result)"
# The tenant of a log line of the server, in the text form (`tenant=team_a`)
# or the JSON form (`"tenant":"team_a"`).
_ANSI = re.compile(r"\x1b\[[0-9;]*m")
_TENANT_FIELD = re.compile(r'tenant"?\s*[=:]\s*"?([a-z][a-z0-9_]*)')


def build_rows(snapshot):
    """tenant -> the build rows of the tenant."""
    return {tenant: snapshot.db(tenant, "build_rows")
            for tenant in _shared.workload_tenants(snapshot)}


def stuck_rows(rows, now):
    """The faults of the rows of one tenant: a `building` row with no
    heartbeat for `builds.STUCK_BUILDING_SECONDS`, and a failed row with no
    reason."""
    faults = []
    for row in rows:
        name = f"{row.get('package_name')} {row.get('version')}"
        status = row.get("build_status")
        if status == "building":
            beat = parse_time(row.get("build_claimed_at"))
            if beat is None:
                faults.append(f"{name} is building with no heartbeat")
            elif now - beat > builds.STUCK_BUILDING_SECONDS:
                faults.append(f"{name} is building, and its last heartbeat was "
                              f"{int(now - beat)} s ago")
        elif status == "failed" and not str(row.get("build_error") or "").strip():
            faults.append(f"{name} failed with no reason")
    return faults


def waits(lines):
    """(tenant or "", epoch) of each log line of a build that waited on the
    cluster cap."""
    found = []
    for line in lines:
        at = parse_time(line.get("at"))
        if at is None:
            continue
        text = _ANSI.sub("", line.get("text") or "")
        match = _TENANT_FIELD.search(text)
        found.append((match.group(1) if match else "", at))
    return found


def register(registry):
    _shared.need_clock(registry)
    _shared.need_driver_runs(registry)
    registry.need_db("build_rows", BUILD_ROWS_SQL)
    registry.need_logs("build_waits", "server", workload.BUILD_WAITS_CLUSTER)
    for kind, package in sorted(workload.TARGETS.items()):
        registry.need_api(f"versions_target_{kind}",
                          "/v1/tenants/{tenant}/workflows/" + package + "/versions")

    def settled(snapshot, tenant, action):
        """The accepted records of one action that are old enough for their
        build to be over."""
        now = _shared.clock(snapshot)
        return [record for record in _shared.driver_actions(snapshot, tenant)
                if record.get("action") == action and _shared.accepted(record)
                and now - record["at_epoch"] >= _shared.SETTLE_SECONDS]

    @registry.rule("publishing.new_version_built", "publish.own_package", CHAPTER,
                   tolerates=("postgres_away", "restart_server"),
                   about="each version a team published is built, and no publish was refused "
                         "(the restart count is judged by the feature, not here)")
    def new_version_built(snapshot):
        now = _shared.clock(snapshot)
        wrong = []
        judged = 0
        for tenant in _shared.workload_tenants(snapshot):
            for record in _shared.driver_actions(snapshot, tenant):
                status = record.get("status")
                if (record.get("action") == "publish" and isinstance(status, int)
                        and not _shared.accepted(record)
                        and now - record["at_epoch"] <= 3 * workload.SLOT_SECONDS):
                    judged += 1
                    wrong.append(f"{tenant}: the publish of {record.get('package')} "
                                 f"{record.get('version')} at {record.get('at')} answered {status}")
            for record in settled(snapshot, tenant, "publish"):
                kind = _shared.kind_of(record.get("package"))
                if kind is None:
                    continue
                judged += 1
                row = _shared.versions(snapshot, tenant, kind).get(str(record.get("version")))
                if row is None:
                    wrong.append(f"{tenant}: {record.get('package')} {record.get('version')} was "
                                 "accepted and is not in the versions list")
                elif row.get("superseded") and row.get("build_status") == "pending":
                    # A newer version came before this one was built; the
                    # compiler builds the newer one only. The team asked for
                    # the newer one (Dylan, 2026-11-28; CLOACINA-T-1116).
                    continue
                elif (row.get("superseded") and row.get("build_status") == "skipped"
                      and str(row.get("build_error") or "").startswith("superseded")):
                    # The final end of a version superseded before it was
                    # built (CLOACINA-T-1173), for example by the driver's
                    # step back to an older version.
                    continue
                elif row.get("build_status") != "success":
                    wrong.append(f"{tenant}: {record.get('package')} {record.get('version')}, "
                                 f"published at {record.get('at')}, is {row.get('build_status')}")
        if wrong:
            return broken(f"{len(wrong)} of {judged} publishes did not end as a built version", wrong)
        if not judged:
            return unknown("no publish is old enough to judge yet")
        return holds(f"{judged} published versions are built")

    @registry.rule("publishing.bad_build_keeps_running", "publish.bad_build", CHAPTER,
                   about="a version with a build error is marked failed and is not in service, "
                         "and the package still has a built version in service")
    def bad_build_keeps_running(snapshot):
        wrong = []
        judged = 0
        for tenant in _shared.workload_tenants(snapshot):
            for record in settled(snapshot, tenant, "publish_broken"):
                kind = _shared.kind_of(record.get("package"))
                if kind is None:
                    continue
                judged += 1
                rows = _shared.versions(snapshot, tenant, kind)
                row = rows.get(str(record.get("version")))
                name = f"{tenant}: {record.get('package')} {record.get('version')}"
                if row is None:
                    wrong.append(f"{name} (build error) is not in the versions list")
                    continue
                if row.get("build_status") != "failed":
                    wrong.append(f"{name} (build error) is {row.get('build_status')}, not failed")
                if row.get("active"):
                    wrong.append(f"{name} (build error) is in service")
                in_service = [r for r in rows.values() if r.get("active")]
                if not in_service:
                    wrong.append(f"{tenant}: {record.get('package')} has no version in service "
                                 "after the failed build")
                elif in_service[0].get("build_status") != "success":
                    wrong.append(f"{tenant}: {record.get('package')} has "
                                 f"{in_service[0].get('version')} in service, which is "
                                 f"{in_service[0].get('build_status')}")
        if wrong:
            return broken(f"{len(wrong)} faults after {judged} publishes with a build error", wrong)
        if not judged:
            return unknown("no publish with a build error is old enough to judge yet")
        return holds(f"{judged} publishes with a build error left a built version in service")

    @registry.rule("publishing.step_back", "publish.step_back", CHAPTER,
                   about="after a team goes back a version, that version is the one in service, "
                         "until the team publishes again")
    def step_back(snapshot):
        now = _shared.clock(snapshot)
        wrong = []
        seen = []
        for tenant in _shared.workload_tenants(snapshot):
            # The last accepted action that changes the version in service.
            changes = [record for record in _shared.driver_actions(snapshot, tenant)
                       if record.get("action") in ("publish", "step_back")
                       and _shared.accepted(record)]
            for kind in sorted(workload.TARGETS):
                mine = [r for r in changes if r.get("package") == workload.TARGETS[kind]]
                if not mine or mine[-1].get("action") != "step_back":
                    continue
                last = mine[-1]
                if now - last["at_epoch"] < STEP_BACK_SETTLE_SECONDS:
                    continue
                rows = _shared.versions(snapshot, tenant, kind)
                in_service = [r.get("version") for r in rows.values() if r.get("active")]
                if in_service == [last.get("version")]:
                    seen.append(f"{tenant} {last.get('package')} {last.get('version')}")
                else:
                    wrong.append(f"{tenant}: went back to {last.get('package')} "
                                 f"{last.get('version')} at {format_time(last['at_epoch'])}; "
                                 f"in service now: {', '.join(map(str, in_service)) or 'nothing'}")
        if wrong:
            return broken("; ".join(wrong), wrong)
        if not seen:
            return unknown("no tenant's last version change is a step back right now")
        return holds("in service after the step back: " + ", ".join(seen))

    # --- build Jobs (COLLIERY-I-0705, CLOACINA-T-1414) -------------------------

    @registry.rule("publishing.builds_as_jobs", "publish.build_job", CHAPTER,
                   about="no tenant namespace has the compiler Deployment of an older server, "
                         "and no compiler pod runs outside a build Job")
    def builds_as_jobs(snapshot):
        seen = snapshot.builds()
        rows = build_rows(snapshot)
        old = builds.old_compilers(seen.get("deployments") or [])
        idle = builds.idle_compiler_pods(seen.get("pods") or [])
        faults = ([f"{name}: a compiler Deployment" for name in old]
                  + [f"{name}: a compiler pod that no Job owns" for name in idle])
        if faults:
            return broken(f"{len(faults)} compilers outside a build Job", faults)
        built = sum(1 for tenant_rows in rows.values() for row in tenant_rows
                    if row.get("build_status") == "success")
        live = builds.live_build_jobs(seen.get("jobs") or [])
        return holds(f"no compiler Deployment and no compiler pod outside a Job in the tenant "
                     f"namespaces; {len(live)} build Jobs live; {built} builds done in 6 hours")

    @registry.rule("publishing.build_waits_at_cap", "publish.build_waits", CHAPTER,
                   tolerates=("postgres_away", "restart_server"),
                   about="no more build Jobs live than the cluster cap; a build that waited on "
                         "the cap did not fail because of its Job, and no build waits too long")
    def build_waits_at_cap(snapshot):
        now = _shared.clock(snapshot)
        seen = snapshot.builds()
        rows = build_rows(snapshot)
        lines = waits(snapshot.logs(None, "build_waits"))
        faults = []
        live = builds.live_build_jobs(seen.get("jobs") or [])
        if len(live) > workload.COMPILER_MAX_BUILDS:
            faults.append(f"{len(live)} build Jobs live, over the cluster cap "
                          f"{workload.COMPILER_MAX_BUILDS}: {', '.join(live)}")
        for tenant, tenant_rows in sorted(rows.items()):
            for row in tenant_rows:
                name = f"{tenant}: {row.get('package_name')} {row.get('version')}"
                created = parse_time(row.get("created_at"))
                status = row.get("build_status")
                if (status == "pending" and not row.get("superseded") and created is not None
                        and now - created > builds.WAIT_LIMIT_SECONDS):
                    faults.append(f"{name} has waited {int(now - created)} s for its build")
                # A row waited when a wait of its tenant came after its
                # publish and before the limit of a wait.
                times = [at for who, at in lines if who in (tenant, "")]
                if created is None or not any(
                        created <= at <= created + builds.WAIT_LIMIT_SECONDS for at in times):
                    continue
                error = str(row.get("build_error") or "")
                if status == "failed" and error.startswith(JOB_FAILURE):
                    faults.append(f"{name} waited on the cluster cap, then its build Job failed: "
                                  f"{error[:200]}")
        if faults:
            return broken(f"{len(faults)} faults of the cluster cap", faults)
        if not lines:
            return unknown(f"no build waited on the cluster cap "
                           f"{workload.COMPILER_MAX_BUILDS} in the kept log yet")
        tenants = sorted({who for who, _ in lines if who}) or ["not named"]
        return holds(f"{len(lines)} waits on the cluster cap {workload.COMPILER_MAX_BUILDS} "
                     f"(tenants: {', '.join(tenants)}); no build that waited failed by its Job; "
                     f"{len(live)} build Jobs live")

    @registry.rule("publishing.build_never_stuck", "publish.build_ends", CHAPTER,
                   tolerates=("postgres_away", "restart_server"),
                   about="no build row stays building with no heartbeat, and each failed build "
                         "has its reason")
    def build_never_stuck(snapshot):
        now = _shared.clock(snapshot)
        rows = build_rows(snapshot)
        faults = []
        failed_by_job = put_back = building = 0
        for tenant, tenant_rows in sorted(rows.items()):
            faults.extend(f"{tenant}: {fault}" for fault in stuck_rows(tenant_rows, now))
            for row in tenant_rows:
                error = str(row.get("build_error") or "")
                if row.get("build_status") == "building":
                    building += 1
                if error.startswith(JOB_FAILURE):
                    failed_by_job += 1
                if error.startswith(PUT_BACK):
                    put_back += 1
        if faults:
            return broken(f"{len(faults)} build rows stuck or with no reason", faults)
        return holds(f"{building} rows building, each with a recent heartbeat; "
                     f"{failed_by_job} rows failed by their Job, with the reason; "
                     f"{put_back} rows put back to pending")
