"""`angreal test bdd standing` — the standing workload of the behaviour suite
(CLOACINA-T-1107) and its checker (CLOACINA-T-1108).

What it does, by flag:

- `--dry-run`: find every chapter, parse every feature, resolve every step
  to exactly one definition, load the checker's rules and check the workload
  description. No cluster, no containers. Safe anywhere.
- `--self-test`: run the unit tests of the suite's shared code and checker.
  No cluster, no server.
- no flag: bring the deployment up (or attach to it), deploy the Redpanda
  broker of the reactors (CLOACINA-T-1393), the receiver and the Postgres pod
  of the provider tasks (CLOACINA-T-1394), the MySQL pod (CLOACINA-T-1395),
  the AWS Emulator of the AWS provider tasks (CLOACINA-T-1396), the tenants
  and the workload, and
  run the workload's feature. The deployment is left
  standing: this is not a test that tears down. The images are tagged with
  the commit and deployed by digest; on a deployment that is up, the server
  and the agents roll to them, and the bring-up fails unless every one of
  their pods runs the pushed digest (CLOACINA-T-1293). With
  `--chart-actuator` a build is a Job that the server starts with the
  compiler image of its settings (COLLIERY-I-0705); no compiler pod runs
  between builds, and the bring-up fails when a tenant namespace still has
  the compiler Deployment of an older server (CLOACINA-T-1414).
- `--chapter NAME`: run that chapter's features against the standing
  deployment (`all` for every chapter).
- `--check`: forward the server and the database to localhost and run the
  checker until stopped. The report is served on localhost.
- `--disturb`: run the disturbance schedule (CLOACINA-T-1109) on the
  standing cluster until stopped; with `--dry-run`, print the schedule and
  its commands and touch nothing. `--disturb-stop` stops it.
- `--down`: remove the cluster and everything in it.

The real run needs Docker, `kubectl` and `helm`, and builds three images
(and the image of the AWS Emulator, when Docker does not have it). It
is the maintainer's to start. See `features/README.md`.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

import angreal  # type: ignore
from harness.k3s import (
    HELM_HINT,
    REGISTRY_HOST,
    REGISTRY_K8S,
    bring_up_cluster,
    helm_deploy_server,
    k3s_compose,
    kube_env,
    prepare_images,
    server_logs,
)
from harness.output import print_section_header
from harness.paths import REPO_ROOT
from harness.processes import require_tool
from harness.waits import wait_http

# The e2e k3s harness. Its bring-up is reused, not copied.
from . import chapters, gherkin
from .server_values import SECRET_KEK, fleet_server_values, with_kept_database
from .standing_world import StandingWorld
from .suite import alerts, builds, disk, disturb, hoststate, receiver, rollout, workload
from .suite.check import DEFAULT_KEEP_SNAPSHOTS

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
bdd = angreal.command_group(
    name="bdd", about="behaviour specs driven against a live deployment"
)


# A second standing deployment on one host: `CLOACINA_BDD_INSTANCE` names it
# (its own compose project and work folder) and `CLOACINA_BDD_PORT_OFFSET`
# moves its forwarded ports. With them, set `CLOACINA_K8S_API_PORT` and
# `CLOACINA_K8S_REGISTRY_PORT` for the cluster's own host ports.
_INSTANCE = os.environ.get("CLOACINA_BDD_INSTANCE", "")
_PORT_OFFSET = int(os.environ.get("CLOACINA_BDD_PORT_OFFSET", "0"))

# This deployment's own names, so it never meets the other lanes.
PROJECT = "cloacina-k8s-bdd-standing" + (f"-{_INSTANCE}" if _INSTANCE else "")
RELEASE = "bdd-standing"
NS = "cloacina-bdd-standing"
BOOTSTRAP_KEY = "bdd-standing-bootstrap-key"
SERVER_PORT = 18100 + _PORT_OFFSET
# Not 15432: the dev Postgres of `angreal services up` holds that port, and a
# forward there would fail or reach the wrong database.
DATABASE_PORT = 15442 + _PORT_OFFSET
REPORT_DIR = REPO_ROOT / "bdd-standing-report"
# Days of finished runs the standing deployment keeps.
RUN_HISTORY_DAYS = workload.RUN_HISTORY_DAYS
# Server replicas of the standing deployment (Dylan, 2026-11-27, on
# COLLIERY-I-0685): a restarted replica is the common case with two.
SERVER_REPLICAS = 2
# Where `--check` forwards the alert receiver and the server's metrics
# listener (CLOACINA-T-1115).
ALERTS_LOCAL_PORT = 18090 + _PORT_OFFSET
RECEIVER_LOCAL_PORT = 18091 + _PORT_OFFSET
METRICS_LOCAL_PORT = 19090 + _PORT_OFFSET
METRICS_PORT = 9090


def _hostdir():
    """The host folder of the deployment, outside `$TMPDIR` (CLOACINA-T-1580).
    The first call after the change copies the files of the old folder."""
    hostdir = hoststate.state_dir(PROJECT)
    copied = hoststate.migrate_once(hoststate.legacy_dir(PROJECT), hostdir)
    if copied:
        print(f"copied {', '.join(copied)} from {hoststate.legacy_dir(PROJECT)} to {hostdir}")
    return hostdir


def _reachable(kubeconfig):
    """True when the cluster's API answers with `kubeconfig`."""
    if not kubeconfig.exists():
        return False
    probe = subprocess.run(["kubectl", "get", "nodes"], env=kube_env(kubeconfig),
                           capture_output=True, text=True, timeout=60, check=False)
    return probe.returncode == 0


def _settings_path():
    return _hostdir() / "checker-settings.json"


def _disturb_settings_path():
    return _hostdir() / "disturb-settings.json"


def _dry_run():
    print_section_header("bdd standing — dry run (no cluster)")
    lines, problems = chapters.dry_run(REPO_ROOT)
    for line in lines:
        print(line)
    if problems:
        print("\nDRY RUN FAILED:")
        for problem in problems:
            print(f"  {problem}")
        return 1
    print("\nok: every feature parses, every step has exactly one definition, "
          "the rules load, the workload description is sound.")
    return 0


def _self_test():
    print_section_header("bdd standing — unit tests of the suite (no server)")
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from suite.tests import run

    return run.main()


def _server_values(tag, agent_ref, chart_actuator, compiler_ref, replicas=SERVER_REPLICAS):
    """The values of the publishing chapter's deployment, changed for a
    deployment that stands: the database keeps its data across a restart of
    its pod, finished runs are removed after a few days, and the server runs
    `replicas` replicas (two by default, so a result can reach a replica that
    did not dispatch its task: the chapter run_once, CLOACINA-T-1110)."""
    base = with_kept_database(fleet_server_values(tag, agent_ref, chart_actuator, compiler_ref))
    if chart_actuator:
        # CLOACINA-T-1394, CLOACINA-T-1414: the build time and the address
        # space of the largest build (DuckDB, the AWS SDK), and one build Job
        # at a time in the cluster.
        base = builds.with_compiler_values(base)
    return base + (
        f"replicaCount: {int(replicas)}\n"
        "retention:\n"
        f"  runHistoryDays: {RUN_HISTORY_DAYS}\n"
        "  outboxAckedSeconds: 3600\n"
        # CLOACINA-T-1115: failed runs alert the suite's receiver.
        "alertWebhook:\n"
        f"  url: {alerts.webhook_url(NS)}\n"
        "  events: [failed]\n"
    )


def _chosen_chapters(name):
    if name == "all":
        return chapters.discover()
    return [chapters.find(name)]


def _check_features(chosen):
    """Step coverage of the chosen chapters, before any container starts."""
    problems = []
    for chapter in chosen:
        for feature in chapters.load_features(chapter, REPO_ROOT):
            found, _ = gherkin.check(feature, chapter.steps)
            problems.extend(found)
    return problems


def _kube_items(kubeconfig, kind):
    """The items of `kubectl get <kind> -A`, or None. Quiet: the check reads
    the pods every few seconds."""
    proc = subprocess.run(["kubectl", "get", kind, "-A", "-o", "json"],
                          env=kube_env(kubeconfig), capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        return None
    try:
        return json.loads(proc.stdout).get("items") or []
    except ValueError:
        return None


def _pinned_images(kubeconfig, tag):
    """The digest the registry holds for each image just pushed, and the ref
    to deploy for it: `registry:5000/<name>:<tag>@<digest>`, or the live ref
    of a Deployment that runs the same digest (CLOACINA-T-1293)."""
    digests = {name: rollout.registry_digest(REGISTRY_HOST, name, tag) for name in rollout.IMAGES}
    deployments = [d for d in (_kube_items(kubeconfig, "deployments") or [])
                   if rollout.in_scope((d.get("metadata") or {}).get("namespace") or "", NS)]
    live = rollout.live_refs(deployments)
    refs = {name: rollout.choose_ref(rollout.pinned_ref(REGISTRY_K8S, name, tag, digests[name]), live)
            for name in rollout.IMAGES}
    return refs, digests


def _compiler_pods(kubeconfig):
    """The pods with the label of the compiler, in every namespace, or None."""
    proc = subprocess.run(["kubectl", "get", "pods", "-A", "-l", builds.COMPILER_SELECTOR,
                           "-o", "json"],
                          env=kube_env(kubeconfig), capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        return None
    try:
        return json.loads(proc.stdout).get("items") or []
    except ValueError:
        return None


class _Forward:
    """A `kubectl port-forward` that is started again when it ends: the pod
    behind a forward is replaced when a disturbance restarts it."""

    def __init__(self, kubeconfig, target, ports, namespace):
        self.args = ["kubectl", "port-forward", target, ports, "-n", namespace]
        self.env = kube_env(kubeconfig)
        self.stop = threading.Event()
        self.proc = None
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self):
        while not self.stop.is_set():
            self.proc = subprocess.Popen(self.args, env=self.env, stdout=subprocess.DEVNULL,
                                         stderr=subprocess.DEVNULL)
            self.proc.wait()
            self.stop.wait(2)

    def close(self):
        self.stop.set()
        if self.proc is not None and self.proc.poll() is None:
            self.proc.terminate()


def _down():
    hostdir = _hostdir()
    compose_env = os.environ.copy()
    compose_env["CLOACINA_K8S_E2E_HOSTDIR"] = str(hostdir)
    print_section_header(f"bdd standing — remove the cluster (project: {PROJECT})")
    require_tool("docker", "install Docker Desktop or colima")
    k3s_compose(["down", "-v"], PROJECT, env=compose_env)
    shutil.rmtree(hostdir, ignore_errors=True)
    # The folder before CLOACINA-T-1580: else the next call copies it back.
    shutil.rmtree(hoststate.legacy_dir(PROJECT), ignore_errors=True)
    print(f"removed. The checker's report and state are kept in {REPORT_DIR}.")
    return 0


def _disk_gate(floor_gib, what):
    """Stop before `what` when the free disk is under the floor
    (CLOACINA-T-1316)."""
    problem = disk.floor_problem(REPO_ROOT, floor_gib)
    if problem:
        print(f"stopped before {what}: {problem}", file=sys.stderr)
        sys.stderr.flush()
        sys.exit(1)
    print(f"free disk: {disk.free_bytes(REPO_ROOT) / disk.GIB:.1f} GiB "
          f"(floor {floor_gib} GiB)")


def _check(interval, port, keep_snapshots):
    """Forward the server and the database, and run the checker until stopped."""
    kubeconfig = _hostdir() / "kubeconfig.host.yaml"
    settings = _settings_path()
    if not kubeconfig.exists() or not settings.exists():
        print(f"no standing deployment found ({kubeconfig} or {settings} is missing).\n"
              "Bring it up first: angreal test bdd standing", file=sys.stderr)
        return 1
    require_tool("kubectl", "sudo port install kubectl")
    print_section_header("bdd standing — the checker (stop with Ctrl-C)")
    forwards = [
        _Forward(kubeconfig, f"svc/{RELEASE}-cloacina-server", f"{SERVER_PORT}:8080", NS),
        _Forward(kubeconfig, f"svc/{RELEASE}-postgresql", f"{DATABASE_PORT}:5432", NS),
        # CLOACINA-T-1115: the alert receiver, and one replica's metrics.
        _Forward(kubeconfig, f"svc/{alerts.NAME}", f"{ALERTS_LOCAL_PORT}:{alerts.PORT}", NS),
        _Forward(kubeconfig, f"svc/{RELEASE}-cloacina-server-metrics",
                 f"{METRICS_LOCAL_PORT}:{METRICS_PORT}", NS),
        # CLOACINA-T-1394: the receiver of the provider tasks.
        _Forward(kubeconfig, f"svc/{receiver.NAME}", f"{RECEIVER_LOCAL_PORT}:{receiver.PORT}", NS),
    ]
    try:
        wait_http(f"http://127.0.0.1:{SERVER_PORT}/ready", timeout_s=60, interval_s=1, request_timeout_s=2)
        from .suite import check

        return check.main(["--config", str(settings), "--out", str(REPORT_DIR),
                           "--interval", str(interval), "--port", str(port), "--record",
                           "--keep-snapshots", str(keep_snapshots),
                           "--kubeconfig", str(kubeconfig), "--namespace", NS,
                           "--alerts-url", f"http://127.0.0.1:{ALERTS_LOCAL_PORT}{alerts.PATH}",
                           "--metrics-url", f"http://127.0.0.1:{METRICS_LOCAL_PORT}/metrics",
                           "--receiver-url",
                           f"http://127.0.0.1:{RECEIVER_LOCAL_PORT}{receiver.PATH}"])
    finally:
        for forward in forwards:
            forward.close()


def _disturb_dry_run():
    print_section_header("bdd standing — the disturbance schedule, dry run (touches nothing)")
    print(disturb.plan_text(time.time()))
    return 1 if disturb.schedule_problems() else 0


def _disturb_stop():
    path = disturb.request_stop(str(_hostdir() / "disturb.stop"))
    print(f"asked the disturbance schedule to stop ({path}). It ends the disturbance in hand, "
          "brings Postgres or the server back if it is down, closes the record, and exits.")
    return 0


def _disturb():
    """Forward the server API, and run the disturbance schedule until stopped."""
    kubeconfig = _hostdir() / "kubeconfig.host.yaml"
    settings_path = _disturb_settings_path()
    if not kubeconfig.exists() or not settings_path.exists():
        print(f"no standing deployment found ({kubeconfig} or {settings_path} is missing).\n"
              "Bring it up first: angreal test bdd standing", file=sys.stderr)
        return 1
    require_tool("kubectl", "sudo port install kubectl")
    settings = disturb.read_settings(str(settings_path))
    print_section_header("bdd standing — the disturbance schedule (stop: --disturb-stop or Ctrl-C)")
    forward = _Forward(kubeconfig, f"svc/{RELEASE}-cloacina-server", f"{SERVER_PORT}:8080", NS)
    try:
        wait_http(f"http://127.0.0.1:{SERVER_PORT}/ready", timeout_s=60, interval_s=1, request_timeout_s=2)
        runner = disturb.Runner(
            # The Kube refuses any kubeconfig but the suite's own path.
            disturb.Kube(str(kubeconfig)),
            disturb.Api(f"http://127.0.0.1:{SERVER_PORT}"),
            settings["keys"],
            disturb.Record(str(REPORT_DIR / "disturbances.jsonl"),
                           str(REPORT_DIR / "disturbance-log.jsonl")),
            # No read keys: the roster (`GET /v1/agents`) needs `agents.read`,
            # which the `read` role does not hold; the write keys do.
            stop_path=str(_hostdir() / "disturb.stop"),
            lock_path=str(_hostdir() / "disturb.lock"),
        )
        print(f"record: {REPORT_DIR / 'disturbances.jsonl'}\nlog:    {REPORT_DIR / 'disturbance-log.jsonl'}")
        return runner.run()
    finally:
        forward.close()


@test()
@bdd()
@angreal.command(
    name="standing",
    about="behaviour suite: the standing workload of several tenants, and its checker "
          "(CLOACINA-T-1107, CLOACINA-T-1108)",
    when_to_use=[
        "checking every chapter's features and steps with --dry-run (no cluster)",
        "running the unit tests of the suite's checker with --self-test (no server)",
        "bringing the standing deployment of the behaviour suite up on k3s",
        "running the checker against the standing deployment with --check",
        "running the disturbance schedule on the standing cluster with --disturb "
        "(--disturb --dry-run prints it and touches nothing)",
    ],
    when_not_to_use=[
        "unit testing the product",
        "a quick check of one change: the full run builds images and leaves a cluster standing",
    ],
    tool=angreal.ToolDescription(
        "Starts the standing k3s cluster of the behaviour suite, which other sessions on this machine "
        "use, or attaches to it. `--down` removes the cluster with its volumes: each database, package and "
        "result in it is gone. `--disturb` stops parts of the cluster on purpose. Do not use `--down` or "
        "`--disturb` unless the user asks for it. `--dry-run`, `--self-test` and `--check` remove nothing.",
        risk_level="destructive",
    ),
)
@angreal.argument(name="dry_run", long="dry-run", takes_value=False, is_flag=True,
                  help="Parse every feature and resolve every step of every chapter; no cluster")
@angreal.argument(name="self_test", long="self-test", takes_value=False, is_flag=True,
                  help="Run the unit tests of the suite's shared code and checker; no server")
@angreal.argument(name="check", long="check", takes_value=False, is_flag=True,
                  help="Run the checker against the standing deployment until stopped")
@angreal.argument(name="disturb_run", long="disturb", takes_value=False, is_flag=True,
                  help="Run the disturbance schedule on the standing cluster until stopped; "
                       "with --dry-run print it and touch nothing")
@angreal.argument(name="disturb_stop", long="disturb-stop", takes_value=False, is_flag=True,
                  help="Stop the disturbance schedule; it ends the disturbance in hand first")
@angreal.argument(name="server_replicas", long="server-replicas", default_value="2",
                  help="Server replicas of the standing deployment (default 2)")
@angreal.argument(name="down", long="down", takes_value=False, is_flag=True,
                  help="Remove the standing cluster and everything in it")
@angreal.argument(name="chapter", long="chapter", default_value="standing",
                  help="The chapter whose features run (default: standing; `all` for every chapter)")
@angreal.argument(name="only", long="only", default_value="",
                  help="Run only these scenario numbers of the chapter, comma-separated")
@angreal.argument(name="skip_build", long="skip-build", takes_value=False, is_flag=True,
                  help="Reuse existing server/agent/compiler images (no rebuild)")
@angreal.argument(name="tag", long="tag", default_value="",
                  help="Image tag pushed to the local registry (default: the commit; "
                       "with --skip-build, bdd-standing)")
@angreal.argument(name="chart_actuator", long="chart-actuator", takes_value=False, is_flag=True,
                  help="Let the server's Kubernetes actuator make the agents and the build Jobs")
@angreal.argument(name="interval", long="interval", default_value="60",
                  help="With --check: seconds between passes of the checker")
@angreal.argument(name="port", long="port", default_value="8377",
                  help="With --check: the port on 127.0.0.1 that serves the report")
@angreal.argument(name="keep_snapshots", long="keep-snapshots",
                  default_value=str(DEFAULT_KEEP_SNAPSHOTS),
                  help=f"With --check: keep the newest N snapshots (default {DEFAULT_KEEP_SNAPSHOTS})")
@angreal.argument(name="disk_floor_gib", long="disk-floor-gib",
                  default_value=str(disk.DEFAULT_FLOOR_GIB),
                  help="Build no image when free disk is under this many GiB "
                       f"(default {disk.DEFAULT_FLOOR_GIB})")
def standing(dry_run=False, self_test=False, check=False, disturb_run=False, disturb_stop=False,
             server_replicas="2", down=False, chapter="standing", only="", skip_build=False,
             tag="", chart_actuator=False, interval="60", port="8377",
             keep_snapshots=str(DEFAULT_KEEP_SNAPSHOTS), disk_floor_gib=str(disk.DEFAULT_FLOOR_GIB)):
    if disturb_stop:
        sys.exit(_disturb_stop())
    if disturb_run:
        code = _disturb_dry_run() if dry_run else _disturb()
        sys.stdout.flush()
        sys.exit(code)
    if dry_run:
        code = _dry_run()
        sys.stdout.flush()
        sys.exit(code)
    if self_test:
        code = _self_test()
        sys.stdout.flush()
        sys.exit(code)
    if down:
        sys.exit(_down())
    if check:
        code = _check(int(interval), int(port), int(keep_snapshots))
        sys.stdout.flush()
        sys.exit(code)

    chosen = _chosen_chapters(chapter)
    problems = _check_features(chosen)
    if problems:
        print("step coverage check failed — run with --dry-run for the list", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        sys.exit(1)
    only_set = {int(n) for n in only.split(",") if n.strip()} if only else None
    floor_gib = int(disk_floor_gib)

    require_tool("docker", "install Docker Desktop or colima")
    require_tool("kubectl", "sudo port install kubectl")
    require_tool("helm", HELM_HINT)

    hostdir = _hostdir()
    kubeconfig = hostdir / "kubeconfig.host.yaml"
    print_section_header(f"cloacina behaviour suite — standing workload (project: {PROJECT})")
    print(f"host kubeconfig dir: {hostdir}")

    compose_env = os.environ.copy()
    compose_env["CLOACINA_K8S_E2E_HOSTDIR"] = str(hostdir)

    # CLOACINA-T-1293: each build carries its commit.
    revision, dirty = rollout.git_commit(REPO_ROOT)
    tag = rollout.choose_tag(tag, skip_build, revision, dirty)
    print(f"commit {revision}{' with changes not committed' if dirty else ''}; image tag {tag}")

    world = StandingWorld(
        project_root=REPO_ROOT,
        kubeconfig=kubeconfig,
        release=RELEASE,
        namespace=NS,
        bootstrap_key=BOOTSTRAP_KEY,
        secret_kek=SECRET_KEK,
        tag=tag,
        settings_path=_settings_path(),
        database_port=DATABASE_PORT,
    )
    fwd = None
    failed = False
    deployed = None
    try:
        print("\n--- bring up k3s + registry (or attach to them) ---\n")
        # CLOACINA-T-1580: a k3s container that is there is never made again.
        hoststate.attach(PROJECT, hostdir, kubeconfig, reachable=_reachable,
                         bring_up=lambda: bring_up_cluster(PROJECT, hostdir, compose_env,
                                                               kubeconfig, reuse=True))

        print("\n--- build/push server + agent images ---\n")
        if not skip_build:
            # CLOACINA-T-1316: the three builds use the repository as context.
            print(disk.describe_context(REPO_ROOT))
            _disk_gate(floor_gib, "the server and agent images")
        prepare_images(tag, skip_build, fresh_agent=True)
        print("\n--- build/push the compiler image ---\n")
        if not skip_build:
            _disk_gate(floor_gib, "the compiler image")
        world.prepare_compiler_image(skip_build, fresh=True)
        print("\n--- build/push the AWS Emulator image (CLOACINA-T-1396) ---\n")
        emulator_ref = world.prepare_aws_emulator_image(skip_build)
        print(f"  {emulator_ref}")

        print("\n--- the digests of the pushed images ---\n")
        refs, digests = _pinned_images(kubeconfig, tag)
        for name in rollout.IMAGES:
            print(f"  {name}: {refs[name]}")
        agent_ref, compiler_ref = refs[rollout.AGENT], refs[rollout.COMPILER]
        _, server_tag = rollout.split_ref(refs[rollout.SERVER])

        # A roll of pods that run older images is planned: the disturbance
        # record holds it, and the disturbance lock keeps the schedule out.
        pods_before = _kube_items(kubeconfig, "pods") or []
        stale = rollout.stale_pods(pods_before, digests, NS)
        roll = rollout.Roll(disturb.Record(str(REPORT_DIR / "disturbances.jsonl"),
                                           str(REPORT_DIR / "disturbance-log.jsonl")),
                            disturb.Lock(str(hostdir / "disturb.lock")))
        upgrade_started = time.time()
        if stale:
            print(f"\n--- a planned roll: {len(stale)} pod(s) run older images ---\n")
            roll.begin("server and agents", commit=revision, pods=len(stale))
        rolled = False
        restarted = []
        try:
            print("\n--- helm install or upgrade the server (fleet executor, kept database, "
                  "retention) ---\n")
            helm_deploy_server(
                kubeconfig, hostdir,
                _server_values(server_tag, agent_ref, chart_actuator, compiler_ref,
                               replicas=int(server_replicas)),
                release=RELEASE, ns=NS, bootstrap_key=BOOTSTRAP_KEY,
                reuse=True, upgrade_existing=True,
            )

            print("\n--- the alert receiver (CLOACINA-T-1115) ---\n")
            world.deploy_alert_receiver(agent_ref)

            print("\n--- the Redpanda broker of the reactors, a topic and an agent "
                  "environment for each tenant (CLOACINA-T-1393) ---\n")
            world.deploy_redpanda()
            env_changed = world.ensure_tenant_env()

            print("\n--- the receiver and the Postgres pod of the provider tasks "
                  "(CLOACINA-T-1394) ---\n")
            world.deploy_provider_services(agent_ref)

            print("\n--- the MySQL pod of the MySQL tasks (CLOACINA-T-1395) ---\n")
            world.deploy_mysql()

            print("\n--- the AWS Emulator of the AWS provider tasks (CLOACINA-T-1396) ---\n")
            world.deploy_aws_emulator(emulator_ref, agent_ref)

            print("\n--- port-forward the server API ---\n")
            # A forward that starts again when its pod is replaced: the Failure
            # chapter restarts server pods (CLOACINA-T-1112).
            fwd = _Forward(kubeconfig, f"svc/{RELEASE}-cloacina-server", f"{SERVER_PORT}:8080", NS)
            base = f"http://127.0.0.1:{SERVER_PORT}"
            world.base_url = base
            if not wait_http(f"{base}/ready", timeout_s=90, interval_s=1, request_timeout_s=2):
                print(server_logs(kubeconfig, RELEASE, NS))
                raise AssertionError("server /ready never became healthy via port-forward")

            print(f"\n--- the tenants ({', '.join(workload.TENANTS)}), their agents and keys ---\n")
            world.chart_compilers = chart_actuator
            world.agent_image = agent_ref
            world.provision_workload_tenants(compiler_ref, agent_ref=None if chart_actuator else agent_ref)
            # Agents that ran before their tenant's environment changed start
            # again with it.
            restarted = world.restart_agents(env_changed)
            if restarted:
                print(f"  agents restarted for their tenant's environment: {', '.join(restarted)}")

            if chart_actuator:
                # CLOACINA-T-1414: the server deletes the compiler Deployment
                # of an older server at its first tick as leader. After it, a
                # compiler pod lives only in a build Job.
                print("\n--- check: no tenant namespace has a compiler Deployment, and no "
                      "compiler pod runs outside a build Job ---\n")
                problems = builds.wait_for_no_old_compilers(
                    lambda: _kube_items(kubeconfig, "deployments"),
                    lambda: _compiler_pods(kubeconfig))
                if problems:
                    raise AssertionError("the compilers of an older server are still there:\n  "
                                         + "\n  ".join(problems))
                print("  none")

            print("\n--- check: every server and agent pod (and each compiler of the suite's own) "
                  "runs the pushed images ---\n")
            problems, counts = rollout.wait_for_images(lambda: _kube_items(kubeconfig, "pods"),
                                                       digests, NS)
            if problems:
                raise AssertionError("the pods do not run the images just pushed:\n  "
                                     + "\n  ".join(problems))
            print("  " + ", ".join(f"{name}: {count} container(s)" for name, count in counts.items()))
            rolled = True
        finally:
            if roll.entry is not None:
                roll.end("rolled to the new images" if rolled else "the roll failed", commit=revision)
        if not stale:
            before = set(rollout.server_pods(pods_before, NS))
            after = set(rollout.server_pods(_kube_items(kubeconfig, "pods") or [], NS))
            if before - after:
                roll.after_the_fact(upgrade_started, "server and agents",
                                    "server pods restarted with no window open", commit=revision)
            elif restarted:
                roll.after_the_fact(upgrade_started, "agents",
                                    "agents restarted for their tenant's environment",
                                    commit=revision)
        deployed = rollout.deployed_record(revision, dirty, tag, refs, digests, time.time())
        rollout.write_deployed(str(REPORT_DIR / "deployed.json"), deployed)
        print(rollout.describe(deployed))

        print("\n--- build cloacinactl (host) ---\n")
        world.build_cloacinactl()

        for one in chosen:
            for feature in chapters.load_features(one, REPO_ROOT):
                results = gherkin.run(feature, one.steps, world, only=only_set)
                # CLOACINA-T-1293: the report names the commit it tested.
                text = rollout.describe(deployed) + "\n\n" + gherkin.report(feature, results)
                print("\n" + "=" * 64)
                print(text)
                report_file = REPO_ROOT / f"bdd-{one.name}-report.txt"
                report_file.write_text(text)
                print(f"(written to {report_file})")
                failed = failed or gherkin.run_failed(results)

        # The checker and the disturbance schedule need their settings
        # whatever chapter ran.
        world.write_checker_settings()
        world.write_disturb_settings(_disturb_settings_path())
    finally:
        # angreal's Python does not flush on sys.exit.
        sys.stdout.flush()
        sys.stderr.flush()
        if fwd is not None:
            fwd.close()
        if deployed is not None:
            print(f"\n{rollout.describe(deployed)}")
        print(f"\nThe deployment is left standing.\n"
              f"  KUBECONFIG={kubeconfig}\n"
              f"  checker:  angreal test bdd standing --check   (report: http://127.0.0.1:8377/)\n"
              f"  disturb:  angreal test bdd standing --disturb (stop: --disturb-stop)\n"
              f"  remove:   angreal test bdd standing --down")
        sys.stdout.flush()
    if failed:
        sys.exit(1)
