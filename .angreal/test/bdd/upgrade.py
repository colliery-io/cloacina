"""`angreal test bdd upgrade` — the rolling upgrade of the behaviour suite
(CLOACINA-T-1046).

Installs the previous release on k3s in Docker (its server chart and images,
two server replicas), sets up two teams on it with the previous release's
`cloacinactl`, upgrades to the build under test in the order of the
compatibility promise, and runs `features/upgrade/rolling_upgrade.feature`:
one scenario for each check, by name. The cluster is removed at the end.

The previous version:

- default: the newest `vX.Y.Z` tag of the same major below the build's
  version, or equal to it when HEAD is past that tag. Its server, agent and
  compiler images and its chart come from ghcr.io; its `cloacinactl` from the
  release's tarball. Its compiler runs with no `--dev-workspace`, so the Rust
  package resolves the previous minor from crates.io. When that release is
  before 0.13.0 the run stops with exit 0: the upgrade to 0.13.0 is a full
  stop, and the rolling promise starts there.
- `--previous vX.Y.Z`: that release tag.
- `--previous-ref REF`: any git ref. The driver builds its images and its
  `cloacinactl` from a worktree of the ref, and its compiler is the dev image
  (`docker/Dockerfile.compiler`) with `--dev-workspace`: the crates of a ref
  are on no registry. For a run of the harness itself before a release
  exists, for example `--previous-ref origin/main` on a branch.

`--mode full-stop` (CLOACINA-T-1368) runs `features/upgrade/full_stop_upgrade.feature`
in place of the rolling one: the steps of "The upgrade from 0.12 to 0.13.0"
in the Kubernetes how-to (every server and compiler to zero, a backup,
`helm upgrade` with the values of the new chart, the first start, the
compilers, the agents). It applies from any release of the same major one
minor back, 0.12 included. A release that published no agent or compiler
image (before 0.13.0) gets them built from its tag, with its own
Dockerfiles; its server image, chart and `cloacinactl` come from the
release.

`--plan` prints the previous version and whether the run applies, writes
`run`, `previous` and `reason` to `$GITHUB_OUTPUT` when it is set, and
starts nothing. `--dry-run` parses the feature and resolves each step.

The real run needs Docker, `kubectl` and `helm`, and the ports of the k3s
substrate (6443, 5050): not on a host where another lane holds them.
"""

from __future__ import annotations

import os
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import uuid
from pathlib import Path

import angreal  # type: ignore
from harness.k3s import (
    BOOTSTRAP_SECRET,
    CHART_DIR,
    COMPOSE_FILE,
    HELM_HINT,
    REGISTRY_HOST,
    REGISTRY_K8S,
    bring_up_cluster,
    image_exists,
    k3s_compose,
    kube_env,
    kubectl,
)
from harness.output import print_section_header
from harness.paths import REPO_ROOT
from harness.processes import require_tool, run
from harness.waits import wait_http

sys.path.insert(0, str(REPO_ROOT / "scripts"))
import fetch_retry

from . import gherkin, upgrade_plan
from .server_values import SECRET_KEK, fleet_server_values, with_kept_database
from .upgrade_world import Release, UpgradeWorld

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
bdd = angreal.command_group(
    name="bdd", about="behaviour specs driven against a live deployment"
)

FEATURES = {
    "rolling": REPO_ROOT / "features" / "upgrade" / "rolling_upgrade.feature",
    "full-stop": REPO_ROOT / "features" / "upgrade" / "full_stop_upgrade.feature",
}
REPORT_FILE = REPO_ROOT / "bdd-upgrade-report.txt"
MIGRATIONS = REPO_ROOT / "crates" / "cloacina-storage" / "src" / "database" / "migrations" / "postgres"
PLUGIN_SOURCE = REPO_ROOT / "crates" / "cloacina-workflow-plugin" / "src" / "lib.rs"

RELEASE = "bdd-upgrade"
NS = "cloacina-bdd-upgrade"
BOOTSTRAP_KEY = "bdd-upgrade-bootstrap-key"
FWD_PORT = 18101
GHCR = "ghcr.io/colliery-io"
RELEASES_URL = "https://github.com/colliery-io/cloacina/releases/download"
PREVIOUS_TAG = "upgrade-previous"


def _git(*args):
    proc = subprocess.run(["git", "-C", str(REPO_ROOT), *args], capture_output=True, text=True,
                          check=False)
    return proc.stdout.strip() if proc.returncode == 0 else ""


def _build_version():
    return upgrade_plan.workspace_version((REPO_ROOT / "Cargo.toml").read_text())


def _resolve(previous, previous_ref, mode="rolling"):
    """What the run upgrades from: a dict with `mode` (tag or ref), `label`,
    `run` and `reason`."""
    build = _build_version()
    if previous_ref:
        return {"mode": "ref", "label": previous_ref, "run": True, "build": build,
                "reason": f"the images of {previous_ref} are built by the run ({mode})"}
    tag = previous or upgrade_plan.default_previous(
        _git("tag", "--list", "v*").splitlines(), build,
        _git("tag", "--points-at", "HEAD").splitlines())
    allowed, reason = upgrade_plan.allowed(mode, tag, build)
    return {"mode": "tag", "label": tag or "", "run": allowed, "build": build,
            "reason": reason or f"{mode} upgrade from {tag} to {build}"}


def _write_github_output(plan):
    path = os.environ.get("GITHUB_OUTPUT")
    if not path:
        return
    with open(path, "a", encoding="utf-8") as out:
        out.write(f"run={'true' if plan['run'] else 'false'}\n")
        out.write(f"previous={plan['label']}\n")
        out.write(f"reason={plan['reason']}\n")


def _dry_run(feature, registry):
    print_section_header("bdd upgrade — dry run (no cluster)")
    print(f"feature: {feature.path}\nscenarios: {len(feature.scenarios)}")
    problems, notes = gherkin.check(feature, registry)
    for note in notes:
        print(f"  note: {note}")
    if problems:
        print("\nDRY RUN FAILED:")
        for problem in problems:
            print(f"  {problem}")
        return 1
    for number, scenario in enumerate(feature.scenarios, start=1):
        mark = f"  [gap {', '.join(scenario.gap_tasks)}]" if scenario.is_gap else ""
        print(f"  {number}. {scenario.name}{mark}")
    print("\nok: every step has exactly one definition.")
    return 0


def _values(previous):
    """The server values of the install: the publishing chapter's (fleet
    executor, a KEK, agents applied by the driver), with a kept database,
    two replicas and the previous release's image. `helm upgrade` uses the
    same file and sets only the image."""
    base = fleet_server_values(PREVIOUS_TAG, previous.agent_ref, False)
    image = (f"  repository: {REGISTRY_K8S}/cloacina-server\n  tag: {PREVIOUS_TAG}\n")
    assert image in base, "the e2e server values changed: the image block was not found"
    base = base.replace(image, f"  repository: {previous.server_repository}\n"
                               f"  tag: {previous.server_tag}\n")
    return with_kept_database(base) + "replicaCount: 2\n"


def _image(dockerfile, ref, context):
    run(["docker", "build", "-t", ref, "-f", str(context / dockerfile), str(context)])


def _push(host_ref, skip_build, dockerfile, context):
    if not (skip_build and image_exists(host_ref)):
        if skip_build:
            print(f"error: --skip-build but {host_ref} is not present", file=sys.stderr)
            sys.exit(2)
        _image(dockerfile, host_ref, context)
    run(["docker", "push", host_ref])


def _current_release(tag, skip_build, build):
    """The build under test: its three images, built from this tree (or
    taken as they are with --skip-build) and pushed to the local registry."""
    refs = {}
    for name, dockerfile in (("cloacina-server", "Dockerfile"),
                             ("cloacina-agent", "docker/Dockerfile.agent"),
                             ("cloacina-compiler", "deploy/docker/compiler.Dockerfile")):
        _push(f"{REGISTRY_HOST}/{name}:{tag}", skip_build, dockerfile, REPO_ROOT)
        refs[name] = f"{REGISTRY_K8S}/{name}:{tag}"
    target = Path(os.environ.get("CARGO_TARGET_DIR") or (REPO_ROOT / "target"))
    run(["cargo", "build", "--bin", "cloacinactl"])
    return Release(label="this tree", version=build,
                   server_repository=f"{REGISTRY_K8S}/cloacina-server", server_tag=tag,
                   agent_ref=refs["cloacina-agent"], compiler_ref=refs["cloacina-compiler"],
                   compiler_dev_workspace=False, cloacinactl=target / "debug" / "cloacinactl",
                   chart=(CHART_DIR, None))


def _download_cloacinactl(tag, hostdir):
    asset = upgrade_plan.cli_asset(tag, platform.system(), platform.machine())
    folder = hostdir / "previous-cloacinactl"
    folder.mkdir(exist_ok=True)
    archive = folder / asset
    print(f"downloading {RELEASES_URL}/{tag}/{asset}")
    archive.write_bytes(fetch_retry.fetch(f"{RELEASES_URL}/{tag}/{asset}").body)
    with tarfile.open(archive) as tar:
        member = tar.getmember("cloacinactl")
        tar.extract(member, folder)
    binary = folder / "cloacinactl"
    binary.chmod(0o755)
    return binary


def _published(ref):
    """Whether the registry has the image (`docker manifest inspect`)."""
    proc = subprocess.run(["docker", "manifest", "inspect", ref], capture_output=True,
                          text=True, check=False)
    return proc.returncode == 0


def _image_of_tag(name, dockerfile, tag, hostdir):
    """The ghcr image of a release, or, when the release published none (the
    agent and compiler images start with 0.13.0, CLOACINA-T-1088), the image
    built from the tag with the release's own Dockerfile, in the local
    registry. The compiler Dockerfile is the published one: no
    `--dev-workspace`, crates from crates.io."""
    version = tag.lstrip("v")
    ref = f"{GHCR}/{name}:{version}"
    if _published(ref):
        return ref
    source = hostdir / "previous-source"
    if not source.exists():
        run(["git", "-C", str(REPO_ROOT), "worktree", "add", "--detach", str(source), tag])
    print(f"{ref} is not published: building it from {tag} ({dockerfile})")
    host_ref = f"{REGISTRY_HOST}/{name}:{PREVIOUS_TAG}"
    _push(host_ref, False, dockerfile, source)
    return f"{REGISTRY_K8S}/{name}:{PREVIOUS_TAG}"


def _previous_from_tag(tag, hostdir):
    version = tag.lstrip("v")
    return Release(label=tag, version=version,
                   server_repository=f"{GHCR}/cloacina-server", server_tag=version,
                   agent_ref=_image_of_tag("cloacina-agent", "docker/Dockerfile.agent", tag,
                                           hostdir),
                   compiler_ref=_image_of_tag("cloacina-compiler",
                                              "deploy/docker/compiler.Dockerfile", tag, hostdir),
                   compiler_dev_workspace=False,
                   cloacinactl=_download_cloacinactl(tag, hostdir),
                   chart=(f"oci://{GHCR}/charts/cloacina-server", version))


def _previous_from_ref(ref, hostdir):
    """The previous side from a git ref: its images (taken as they are when
    already tagged for the local registry, else built from a worktree of the
    ref) and its cloacinactl, built from the same worktree."""
    source = hostdir / "previous-source"
    run(["git", "-C", str(REPO_ROOT), "worktree", "add", "--detach", str(source), ref])
    version = upgrade_plan.workspace_version((source / "Cargo.toml").read_text())
    refs = {}
    for name, dockerfile in (("cloacina-server", "Dockerfile"),
                             ("cloacina-agent", "docker/Dockerfile.agent"),
                             ("cloacina-compiler", "docker/Dockerfile.compiler")):
        host_ref = f"{REGISTRY_HOST}/{name}:{PREVIOUS_TAG}"
        _push(host_ref, image_exists(host_ref), dockerfile, source)
        refs[name] = f"{REGISTRY_K8S}/{name}:{PREVIOUS_TAG}"
    target = hostdir / "previous-target"
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target)
    subprocess.run(["cargo", "build", "-p", "cloacinactl", "--manifest-path",
                    str(source / "Cargo.toml")], env=env, check=True)
    return Release(label=ref, version=version,
                   server_repository=f"{REGISTRY_K8S}/cloacina-server", server_tag=PREVIOUS_TAG,
                   agent_ref=refs["cloacina-agent"], compiler_ref=refs["cloacina-compiler"],
                   compiler_dev_workspace=True, cloacinactl=target / "debug" / "cloacinactl",
                   chart=(source / "charts" / "cloacina-server", None))


def _install_previous(world, previous, kubeconfig):
    kubectl(["create", "namespace", NS], kubeconfig)
    kubectl(["create", "secret", "generic", BOOTSTRAP_SECRET, "-n", NS,
                  f"--from-literal=bootstrap-key={BOOTSTRAP_KEY}"], kubeconfig)
    chart, version = previous.chart
    cmd = ["helm", "install", RELEASE, str(chart), "-n", NS, "-f",
           str(world.previous_values_path),
           "--wait", "--timeout=10m"]
    if version:
        cmd += ["--version", version]
    try:
        run(cmd, env=kube_env(kubeconfig))
    except subprocess.CalledProcessError:
        kubectl(["get", "pods", "-A"], kubeconfig, check=False)
        raise
    kubectl(["rollout", "status", f"deploy/{RELEASE}-cloacina-server", "-n", NS,
                  "--timeout=5m"], kubeconfig)


@test()
@bdd()
@angreal.command(
    name="upgrade",
    about="behaviour suite: a rolling or full-stop upgrade from the previous release with runs "
          "in flight (CLOACINA-T-1046, CLOACINA-T-1368)",
    when_to_use=[
        "checking a rolling upgrade from the previous release to this tree on k3s",
        "checking the full-stop upgrade steps (0.12 to 0.13.0) with --mode full-stop",
        "parsing the upgrade feature and checking step coverage with --dry-run (no cluster)",
        "printing which release the run upgrades from with --plan (no cluster)",
    ],
    when_not_to_use=["unit testing", "a host where the standing deployment holds ports 6443 and 5050"],
    tool=angreal.ToolDescription(
        "Starts a k3s cluster in Docker with a compose project of its own. At the end it removes the "
        "containers and the volumes of that project, and nothing of a different project. "
        "With `--no-cleanup` they stay. `--dry-run` and `--plan` start and remove nothing.",
        risk_level="destructive",
    ),
)
@angreal.argument(name="dry_run", long="dry-run", takes_value=False, is_flag=True,
                  help="Parse the feature and check step coverage; start no containers")
@angreal.argument(name="plan", long="plan", takes_value=False, is_flag=True,
                  help="Print the previous version and whether the run applies; start nothing")
@angreal.argument(name="previous", long="previous", default_value="",
                  help="The release tag to upgrade from (default: the last release before this build)")
@angreal.argument(name="previous_ref", long="previous-ref", default_value="",
                  help="A git ref to upgrade from; its images are built by the run")
@angreal.argument(name="skip_build", long="skip-build", takes_value=False, is_flag=True,
                  help="Use the images of the build under test already tagged for the local "
                       "registry; build none of them")
@angreal.argument(name="no_cleanup", long="no-cleanup", takes_value=False, is_flag=True,
                  help="Leave the k3s cluster up for inspection")
@angreal.argument(name="only", long="only", default_value="",
                  help="Run only these scenario numbers, comma-separated (the first two always run)")
@angreal.argument(name="tag", long="tag", default_value="bdd-upgrade",
                  help="Image tag of the build under test in the local registry")
@angreal.argument(name="mode", long="mode", default_value="rolling",
                  help="rolling (default), or full-stop: every server and compiler to zero, "
                       "backup, helm upgrade, first start, compilers, agents (CLOACINA-T-1368)")
def upgrade(dry_run=False, plan=False, previous="", previous_ref="", skip_build=False,
            no_cleanup=False, only="", tag="bdd-upgrade", mode="rolling"):
    from . import upgrade_steps

    mode = (mode or "rolling").strip()
    if mode not in upgrade_plan.MODES:
        print(f"error: --mode must be one of {', '.join(upgrade_plan.MODES)}, not {mode!r}",
              file=sys.stderr)
        sys.exit(2)
    feature_path = FEATURES[mode]
    feature = gherkin.parse(feature_path.read_text(),
                            path=str(feature_path.relative_to(REPO_ROOT)))
    registry = upgrade_steps.steps
    if dry_run:
        code = _dry_run(feature, registry)
        sys.stdout.flush()
        sys.exit(code)

    resolved = _resolve(previous, previous_ref, mode)
    print(f"build under test: {resolved['build']}; previous: {resolved['label'] or 'none'} "
          f"({resolved['mode']}); mode: {mode}; run: {resolved['run']}; {resolved['reason']}")
    if plan or not resolved["run"]:
        _write_github_output(resolved)
        if not resolved["run"]:
            print(f"nothing to check: {resolved['reason']}")
        sys.stdout.flush()
        sys.exit(0)

    problems, _ = gherkin.check(feature, registry)
    if problems:
        print("step coverage check failed — run with --dry-run for the list", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        sys.exit(1)
    only_set = {1, 2} | {int(n) for n in only.split(",") if n.strip()} if only else None

    require_tool("docker", "install Docker Desktop or colima")
    require_tool("kubectl", "sudo port install kubectl")
    require_tool("helm", HELM_HINT)

    project = f"cloacina-k8s-bdd-upgrade-{uuid.uuid4().hex[:8]}"
    hostdir = Path(tempfile.mkdtemp(prefix="cloacina-k8s-bdd-upgrade-"))
    kubeconfig = hostdir / "kubeconfig.host.yaml"
    compose_env = os.environ.copy()
    compose_env["CLOACINA_K8S_E2E_HOSTDIR"] = str(hostdir)
    print_section_header(f"cloacina {mode} upgrade (project: {project})")

    fwd = None
    source = hostdir / "previous-source"
    failed = False
    try:
        print("\n--- bring up k3s + registry ---\n")
        bring_up_cluster(project, hostdir, compose_env, kubeconfig)

        print("\n--- the build under test: images and cloacinactl ---\n")
        current = _current_release(tag, skip_build, resolved["build"])
        print(f"\n--- the previous release: {resolved['label']} ---\n")
        if resolved["mode"] == "ref":
            prior = _previous_from_ref(resolved["label"], hostdir)
        else:
            prior = _previous_from_tag(resolved["label"], hostdir)

        values_path = hostdir / "values.yaml"
        values_path.write_text(_values(prior))
        previous_values_path = hostdir / "values-previous.yaml"
        previous_values_path.write_text(
            upgrade_plan.previous_values(values_path.read_text(), prior.version))
        world = UpgradeWorld(
            previous=prior, current=current, hostdir=hostdir, values_path=values_path,
            previous_values_path=previous_values_path, mode=mode,
            plugin_interface=upgrade_plan.plugin_interface_version(PLUGIN_SOURCE.read_text()),
            newest_migration=upgrade_plan.newest_migration(os.listdir(MIGRATIONS)),
            project_root=REPO_ROOT, kubeconfig=kubeconfig, release=RELEASE, namespace=NS,
            bootstrap_key=BOOTSTRAP_KEY, secret_kek=SECRET_KEK, tag=tag,
        )

        print("\n--- helm install the previous release (two replicas) ---\n")
        _install_previous(world, prior, kubeconfig)

        print("\n--- port-forward the server API ---\n")
        # A forward follows one pod and the roll replaces each one: this one
        # moves to another ready pod when its pod goes (api_forward).
        fwd = world.start_forward(FWD_PORT)
        if not wait_http(f"{world.base_url}/ready", timeout_s=120, interval_s=1, request_timeout_s=2):
            raise AssertionError("server /ready never became healthy via port-forward")

        print("\n--- the two teams: keys, compilers and agents of the previous release ---\n")
        world.provision_tenants(prior.compiler_ref, agent_ref=prior.agent_ref)

        results = gherkin.run(feature, registry, world, only=only_set)
        text = gherkin.report(feature, results)
        print("\n" + "=" * 64)
        print(text)
        REPORT_FILE.write_text(text)
        print(f"(written to {REPORT_FILE})")
        failed = gherkin.run_failed(results)
    finally:
        sys.stdout.flush()
        sys.stderr.flush()
        if fwd is not None:
            fwd.close()
        if no_cleanup:
            print(f"\n--no-cleanup: cluster left up.\n  KUBECONFIG={kubeconfig}\n"
                  f"  teardown: CLOACINA_K8S_E2E_HOSTDIR={hostdir} "
                  f"docker compose -f {COMPOSE_FILE} -p {project} down -v")
        else:
            print(f"\n--- cleanup: docker compose -p {project} down -v ---\n")
            k3s_compose(["down", "-v"], project, env=compose_env)
            if source.exists():
                run(["git", "-C", str(REPO_ROOT), "worktree", "remove", "--force",
                          str(source)], check=False)
            shutil.rmtree(hostdir, ignore_errors=True)
        sys.stdout.flush()
    if failed:
        sys.exit(1)
