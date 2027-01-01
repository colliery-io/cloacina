# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""UI acceptance e2e lane (COLLIERY-I-0116 / CLOACINA-T-0661).

Orchestrates the full stack and drives the SPA with Playwright:

  postgres (fresh DB) → cloacina-server (CORS) → cloacina-compiler
  → build + serve the SPA → seed the workload (CLOACINA-T-0660) → Playwright.

The seed harness writes its execution IDs to a summary file which we forward
to Playwright (E2E_*), so the specs can open the in-flight + failed runs
directly. `--smoke` runs just the @smoke subset (the PR gate); the full suite
is the nightly gate — same fast-PR / full-nightly split as the SDK matrix.
"""

import contextlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

import angreal  # type: ignore
from harness.api import request, request_json
from harness.cloacinactl import ENDED, cloacinactl
from harness.docker import dev_compose, start_dev_services
from harness.fixtures import copy_package, stage_fixture
from harness.output import print_final_success, print_section_header
from harness.paths import FIXTURES, REPO_ROOT
from harness.postgres import RunDatabase, named_database, run_database
from harness.processes import stop_process
from harness.services import SINGLE_TRUST, start_compiler, start_server, wait_server
from harness.waits import require_http, wait_for

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)

SERVER_BIND = "127.0.0.1:18085"
SERVER_URL = f"http://{SERVER_BIND}"
COMPILER_BIND = "127.0.0.1:19001"
PREVIEW_PORT = 4173
PREVIEW_URL = f"http://localhost:{PREVIEW_PORT}"
BOOTSTRAP_KEY = "ui-e2e-bootstrap-key"
# Tenants the lane creates (the acme auth specs connect into `acme`).
LANE_TENANTS = ("acme",)

# CLOACINA-T-1644: the lane signs in through the Dex of the dev compose file
# (`.angreal/dex-config.yaml`). The user `alice@acme.com` gets two tenants
# from the allowlist, so the sign-in shows the tenant picker.
DEX_ISSUER = "http://localhost:5556/dex"
DEX_CONTAINER = "cloacina-dex"
OIDC_REDIRECT_URI = f"{SERVER_URL}/v1/auth/callback"
OIDC_MAP = "domain:acme.com=public:write;domain:acme.com=acme:read"

# Lane-owned archive dir, wiped on each run: the seed harness uploads every
# `.cloacina` in it, so a shared dir let stale archives from other runs decide
# what the lane tested. (CLOACINA-T-0939)
FIXTURES_DIST = FIXTURES / "dist" / "ui-e2e"
DEMO_FIXTURES = ["demo-slow-rust", "demo-fail-rust"]
# Pure-Python packages: no cargo build (the compiler skips them, the server
# imports them through its embedded cloaca), so a computation graph costs the
# lane seconds, not a cold CG dylib build. (CLOACINA-T-0939)
PY_FIXTURES = ["demo-py-graph"]
# The graph that PY_FIXTURES registers; the lane waits for it before the specs.
LANE_GRAPH = "demo_py_graph"
# Packages with docs at each level (CLOACINA-T-1533). The seed harness does not
# upload them: the docs spec uploads them through the UI, so they are packed
# into a dir of their own.
DOCS_DIST = FIXTURES / "dist" / "ui-e2e-docs"
DOCS_RUST_FIXTURE = "docs-rust"
DOCS_PY_FIXTURE = "demo-py-workflow"
# A second version of DOCS_PY_FIXTURE with another `transform` doc
# (CLOACINA-T-1576): the docs spec uploads it after an execution of the first
# version, and the execution keeps the docs of the version it ran.
DOCS_PY_V2 = "0.1.1"
DOCS_PY_V2_ARCHIVE = DOCS_DIST / f"{DOCS_PY_FIXTURE}-{DOCS_PY_V2}.cloacina"
# A package with a cron trigger (CLOACINA-T-1538). The seed harness does not
# upload it: the navigation spec uploads it through the UI and pauses its
# trigger at the end, so its executions stay out of the other specs and out
# of the visual suite. Pure Python, so no cargo build.
TRIGGER_DIST = FIXTURES / "dist" / "ui-e2e-trigger"
TRIGGER_PY_FIXTURE = "demo-py-cron"
UI_DIR = REPO_ROOT / "ui"
HARNESS_DIR = UI_DIR / "harness"
SDK_DIR = REPO_ROOT / "clients" / "typescript"


def _run(cmd, cwd=REPO_ROOT, env=None):
    subprocess.run(cmd, check=True, cwd=str(cwd), env=env)


def _start_dex():
    """Make sure Dex runs with the config of this checkout, and answers.

    A Dex that another checkout started reads the config file of that checkout,
    which can lack the callback of this lane: then this function makes the
    container again.
    """
    start_dev_services("dex")
    knows_lane = subprocess.run(
        ["docker", "exec", DEX_CONTAINER, "grep", "-q", OIDC_REDIRECT_URI,
         "/etc/dex/config.yaml"],
        capture_output=True,
        check=False,
    )
    if knows_lane.returncode != 0:
        dev_compose("up", "-d", "--force-recreate", "dex")
    require_http(f"{DEX_ISSUER}/.well-known/openid-configuration", "Dex", timeout_s=60)


def _build():
    print("Building cloacina-server (embedded-ui) + cloacina-compiler + cloacinactl…")
    # COLLIERY-I-0129: the embedded UI is THE deployment path — the harness runs
    # the SPA from the server binary itself (no vite preview, one origin).
    _run(["cargo", "build", "--features", "embedded-ui",
          "--bin", "cloacina-server", "--bin", "cloacina-compiler", "--bin", "cloacinactl"])


def _pack_fixtures(home: Path):
    """Stage (rewrite __WORKSPACE__ → repo) + pack the demo fixtures."""
    for dist in (FIXTURES_DIST, DOCS_DIST, TRIGGER_DIST):
        if dist.exists():
            shutil.rmtree(dist)
        dist.mkdir(parents=True)
    for fx in DEMO_FIXTURES:
        _pack_rust(home, fx, FIXTURES_DIST / f"{fx}.cloacina")
    for fx in PY_FIXTURES:
        _pack_python(FIXTURES / fx, FIXTURES_DIST / f"{fx}.cloacina")
    _pack_rust(home, DOCS_RUST_FIXTURE, DOCS_DIST / f"{DOCS_RUST_FIXTURE}.cloacina")
    _pack_python(FIXTURES / DOCS_PY_FIXTURE, DOCS_DIST / f"{DOCS_PY_FIXTURE}.cloacina")
    _pack_python(_stage_docs_py_v2(home), DOCS_PY_V2_ARCHIVE)
    _pack_python(
        FIXTURES / TRIGGER_PY_FIXTURE, TRIGGER_DIST / f"{TRIGGER_PY_FIXTURE}.cloacina"
    )


def _stage_docs_py_v2(home: Path) -> Path:
    """Stage DOCS_PY_FIXTURE as version DOCS_PY_V2, with a `why` of
    `transform` that names that version (CLOACINA-T-1576)."""
    staged = copy_package(FIXTURES / DOCS_PY_FIXTURE, home / f"staged-{DOCS_PY_FIXTURE}-{DOCS_PY_V2}")
    toml = staged / "package.toml"
    toml.write_text(toml.read_text().replace('version = "0.1.0"', f'version = "{DOCS_PY_V2}"', 1))
    tasks = staged / "workflow" / "demo_py_workflow" / "tasks.py"
    old_why = "why: Runs in parallel with validate to demonstrate the fan-out shape."
    text = tasks.read_text()
    if old_why not in text:
        raise RuntimeError(f"{tasks}: the transform doc changed; update _stage_docs_py_v2")
    tasks.write_text(text.replace(old_why, f"why: Version {DOCS_PY_V2} runs it beside validate."))
    return staged


def _pack_rust(home: Path, fixture: str, archive: Path):
    """Stage a Rust fixture and pack it."""
    print(f"  packing {fixture}…")
    cloacinactl(home, "package", "pack", str(stage_fixture(home, fixture)), "--out", str(archive))


def _pack_python(src: Path, archive: Path):
    """Pack a pure-Python package the way docker/pack-demo-fixtures.sh does:
    a bzip2 tar of `<name>-<version>/` holding package.toml + the module tree."""
    import re
    import tarfile

    # [package] name/version are the first two such keys in package.toml; a
    # regex keeps this free of tomllib (Python 3.11+).
    toml = (src / "package.toml").read_text()
    name = re.search(r'^name\s*=\s*"([^"]+)"', toml, re.MULTILINE).group(1)
    version = re.search(r'^version\s*=\s*"([^"]+)"', toml, re.MULTILINE).group(1)
    prefix = f"{name}-{version}"
    print(f"  packing {src.name} (python)…")

    def _no_cache(info):
        return None if "__pycache__" in info.name else info

    with tarfile.open(archive, "w:bz2") as tar:
        tar.add(src, arcname=prefix, filter=_no_cache)


def _get(path: str) -> dict:
    """The JSON of a route of the server, or an empty dict when the call failed."""
    try:
        return request_json("GET", f"{SERVER_URL}{path}", BOOTSTRAP_KEY)
    except (urllib.error.URLError, ValueError):
        return {}


def _wait_graph(name: str, timeout_s: int = 180):
    """Block until the server reports the graph loaded. The graph specs read
    /v1/health/graphs once and skip when it is empty, so a slow load would
    turn them into silent skips. Fail the lane instead."""
    wait_for(
        f"the graph '{name}' to register",
        lambda: any(g.get("name") == name for g in _get("/v1/health/graphs").get("items", [])),
        timeout_s, interval_s=2,
    )


def _wait_execution_done(execution_id: str, timeout_s: int = 180):
    """Block until the execution ends. The visual suite shoots the pages after
    the seeded in-flight run has ended, so every page shows the same runs in
    the same states on each run of the suite. (CLOACINA-T-1572)"""
    wait_for(
        f"the execution {execution_id} to end",
        lambda: _get(f"/v1/tenants/public/executions/{execution_id}").get("status") in ENDED,
        timeout_s, interval_s=2,
    )


def _build_ui():
    # COLLIERY-I-0140 (CLOACINA-T-0932): the UI is a Leptos crate — trunk builds it.
    # node remains only for the Playwright tooling (ui/package.json) and the
    # visual harness.
    print("Building the Leptos UI (trunk)…")
    _run(["trunk", "build", "--release"], cwd=UI_DIR)
    # The seed harness links @cloacina/client from clients/typescript, whose
    # dist/ is built, not committed — build it before the harness installs
    # (fresh runners have no dist/; CLOACINA-T-0938 release follow-through).
    ts_client = REPO_ROOT / "clients" / "typescript"
    if not (ts_client / "dist" / "index.js").exists():
        print("Building @cloacina/client (tsup)…")
        _run(["npm", "ci"], cwd=ts_client)
        _run(["npm", "run", "build"], cwd=ts_client)
    if not (UI_DIR / "node_modules").exists():
        _run(["npm", "install"], cwd=UI_DIR)
    if not (HARNESS_DIR / "node_modules").exists():
        _run(["npm", "install"], cwd=HARNESS_DIR)
    print("Installing Playwright chromium…")
    _run(["npx", "playwright", "install", "chromium"], cwd=UI_DIR)


def _seed(home: Path, summary_file: Path, step_seconds: int):
    env = {
        **os.environ,
        "HARNESS_SERVER_URL": SERVER_URL,
        "HARNESS_API_KEY": BOOTSTRAP_KEY,
        "HARNESS_TENANT": "public",
        "HARNESS_PACKAGE_DIR": str(FIXTURES_DIST),
        "HARNESS_MODE": "seed",
        "HARNESS_STEP_SECONDS": str(step_seconds),
        "HARNESS_SUMMARY_FILE": str(summary_file),
    }
    _run(["node", "src/main.mjs"], cwd=HARNESS_DIR, env=env)


def _visual_run(visual: bool) -> bool:
    return visual or os.environ.get("CLOACINA_E2E_VISUAL") == "1"


def _run_playwright(
    summary_file: Path, bad_pkg: Path, smoke: bool, visual: bool, update_baselines: bool
):
    summary = json.loads(summary_file.read_text())
    env = {
        **os.environ,
        "E2E_BASE_URL": SERVER_URL,  # embedded UI: SPA served by the server itself
        "E2E_SERVER_URL": SERVER_URL,
        "E2E_API_KEY": BOOTSTRAP_KEY,
        "E2E_TENANT": "public",
        "E2E_INFLIGHT_EXECUTION_ID": summary["inflight"]["execution_id"],
        "E2E_FAILED_EXECUTION_ID": summary["failed"]["execution_id"],
        "E2E_VALID_PACKAGE": str(FIXTURES_DIST / "demo-slow-rust.cloacina"),
        "E2E_BAD_PACKAGE": str(bad_pkg),
        "E2E_DOCS_RUST_PACKAGE": str(DOCS_DIST / f"{DOCS_RUST_FIXTURE}.cloacina"),
        "E2E_DOCS_PY_PACKAGE": str(DOCS_DIST / f"{DOCS_PY_FIXTURE}.cloacina"),
        "E2E_DOCS_PY_PACKAGE_V2": str(DOCS_PY_V2_ARCHIVE),
        "E2E_TRIGGER_PY_PACKAGE": str(TRIGGER_DIST / f"{TRIGGER_PY_FIXTURE}.cloacina"),
        "CI": os.environ.get("CI", ""),
    }
    # The @visual suite (CLOACINA-T-0771) is a pixel gate with its own committed
    # baselines — exclude it here so the functional e2e isn't coupled to
    # screenshot baselines. `--visual` (or CLOACINA_E2E_VISUAL=1, COLLIERY-I-0129)
    # runs the @visual suite instead of the functional one, on the same seeded
    # embedded-server stack, in the light and the dark theme (CLOACINA-T-0943).
    # `--update-baselines` writes new baseline images instead of asserting.
    if _visual_run(visual):
        # The detail route the spec shoots: the seeded lane packs demo-slow-rust
        # (the spec's default is the demo stack's demo-py-workflow).
        env["E2E_VISUAL_WORKFLOW"] = "demo-slow-rust"
        env["E2E_VISUAL_GRAPH"] = LANE_GRAPH
        cmd = ["npx", "playwright", "test", "visual.spec.ts", "--reporter=list"]
        if update_baselines:
            cmd.append("--update-snapshots")
    else:
        # @audit = manual UX-walk/screenshot helpers ("not a CI test" per their
        # headers) — they crash-loop on resource-starved runners and gate
        # nothing the tagged parity specs don't already cover.
        cmd = ["npx", "playwright", "test", "--reporter=list", "--grep-invert", "@visual|@audit"]
    if smoke:
        cmd += ["--grep", "@smoke"]
    _run(cmd, cwd=UI_DIR, env=env)


def _create_tenant(name: str):
    # The acme auth specs (tenant-admin/local-auth) connect into the `acme`
    # tenant. CLOACINA_DEMO_TENANT_KEYS seeds the scoped key but NOT the tenant
    # schema — the demo provisions that with a separate `harness-acme` run. The
    # specs only do key/account management (no workflow content), so creating the
    # empty tenant with the bootstrap (god) key is enough for connect to reach
    # Overview. (CLOACINA-T-0787)
    status, body = request("POST", f"{SERVER_URL}/v1/tenants", BOOTSTRAP_KEY, {"name": name})
    # The server answers every creation failure with 400, so the status
    # alone does not say "already exists". Accept the error only when the
    # tenant is really there; otherwise fail the lane here, not later as a
    # search_path 500 on every connect into the tenant. (CLOACINA-T-0937)
    if status >= 400 and name not in _tenant_names():
        raise RuntimeError(f"creating tenant '{name}' failed: HTTP {status}: {body}")


def _tenant_names() -> set:
    return {t["name"] for t in request_json("GET", f"{SERVER_URL}/v1/tenants", BOOTSTRAP_KEY)["items"]}


def _ui_e2e(
    smoke: bool,
    visual: bool = False,
    update_baselines: bool = False,
    named: RunDatabase | None = None,
) -> int:
    if visual:
        label = "visual baselines" if update_baselines else "visual suite"
    else:
        label = "smoke subset" if smoke else "full suite"
    print_section_header(f"UI acceptance e2e ({label})")
    # UI first: the embedded-ui cargo build below runs `trunk build` in ui/
    # via build.rs; prebuilding here also installs the Playwright tooling a
    # fresh CI checkout lacks.
    _build_ui()
    _build()
    # The visual run has no OIDC: an SSO tab would change the shot of the
    # connect screen.
    with_oidc = not _visual_run(visual)
    if with_oidc:
        _start_dex()

    with (
        # CLOACINA-T-1637: a database that the caller names is used as it is.
        (contextlib.nullcontext(named) if named else run_database("ui-e2e")) as database,
        tempfile.TemporaryDirectory(prefix="cloacina-ui-e2e-") as tmp,
    ):
        home = Path(tmp)
        _pack_fixtures(home)

        # Seed the demo tenants/keys the auth specs connect with — the acme
        # tenant-admin (clk_demo_acme_key_0002) + public — matching
        # docker-compose.demo.yml. Without this the acme tenant/key never exist,
        # so tenant-admin.spec.ts / local-auth.spec.ts can't sign in and connect
        # never reaches Overview. (CLOACINA-T-0787)
        server_env = {
            **os.environ,
            "CLOACINA_DEMO_TENANT_KEYS": (
                "public:clk_demo_public_key_0003:admin,"
                "acme:clk_demo_acme_key_0002:admin"
            ),
            # Secrets are part of the UI surface (wave4-admin.spec.ts drives
            # create/rotate/delete) — the lane's server must have a KEK, same
            # value as the demo stack.
            "CLOACINA_SECRET_KEK": "ZGVtby1rZWstZGVtby1rZWstZGVtby1rZWstMDAwMSE=",
        }

        if with_oidc:
            # CLOACINA-T-1644: OIDC sign-in through Dex, for
            # oidc-sign-in.spec.ts. The connect page gets an SSO tab; the
            # tab it opens on does not change.
            server_env.update(
                {
                    "CLOACINA_OIDC_ISSUER": DEX_ISSUER,
                    "CLOACINA_OIDC_CLIENT_ID": "cloacina",
                    "CLOACINA_OIDC_CLIENT_SECRET": "cloacina-dex-secret",
                    "CLOACINA_OIDC_REDIRECT_URI": OIDC_REDIRECT_URI,
                    "CLOACINA_OIDC_MAP": OIDC_MAP,
                    "CLOACINA_OIDC_SUCCESS_REDIRECT": f"{SERVER_URL}/connect",
                }
            )

        server = compiler = None
        try:
            server = start_server(
                home, database.url, SERVER_BIND, BOOTSTRAP_KEY, SINGLE_TRUST, env=server_env
            )
            wait_server(SERVER_BIND, server, timeout_s=60)
            # Create the `acme` tenant schema the auth specs connect into (the
            # scoped key is seeded above, but the tenant itself is not).
            for tenant in LANE_TENANTS:
                _create_tenant(tenant)
            # Compiler is started AFTER the server has migrated the fresh DB —
            # racing migrations collides.
            compiler = start_compiler(home, database.url, COMPILER_BIND)
            require_http(SERVER_URL, "the SPA", timeout_s=60, proc=server)

            summary_file = home / "seed-summary.json"
            # ~40s in-flight window so Playwright reliably opens the slow
            # run while it's still streaming.
            _seed(home, summary_file, step_seconds=8)
            # The harness uploaded the Python graph during the seed; it is
            # normally loaded by now, so this returns at once.
            _wait_graph(LANE_GRAPH)
            if _visual_run(visual):
                inflight = json.loads(summary_file.read_text())["inflight"]
                _wait_execution_done(inflight["execution_id"])

            bad_pkg = home / "bad.cloacina"
            bad_pkg.write_text("this is not a valid cloacina package")

            _run_playwright(summary_file, bad_pkg, smoke, visual, update_baselines)
        finally:
            stop_process(compiler)
            stop_process(server)

    print_final_success(f"UI acceptance e2e passed ({label})")
    return 0


@test()
@angreal.command(
    name="ui-e2e",
    about="UI acceptance e2e — Playwright over the seeded stack (CLOACI-T-0661)",
    long_about=(
        "Boots postgres (fresh DB) + cloacina-server + cloacina-compiler, "
        "builds + serves the SPA, seeds a deterministic workload (T-0660), and "
        "runs the Playwright acceptance suite against it. Full suite by "
        "default; --smoke runs the @smoke subset for the PR gate; --visual "
        "runs the @visual pixel suite in each theme (--update-baselines "
        "refreshes its images). The database is one of the run, in the dev "
        "Postgres; --database-url names a database of the caller, which the lane "
        "uses as it is."
    ),
    when_to_use=["validating the UI end-to-end", "release validation", "nightly"],
    when_not_to_use=["unit testing", "running without docker/node"],
    tool=angreal.ToolDescription(
        "Signs in through the Dex container `cloacina-dex` of the dev services, which each checkout on "
        "this machine shares. When that container has the configuration of a different checkout, this "
        "task removes the container and makes it again, so a sign-in test of a second session can fail. "
        "Look for a session that uses Dex before you start it. `--visual` does not use Dex. The task "
        "removes no volume.",
        risk_level="destructive",
    ),
)
@angreal.argument(
    name="smoke", long="smoke", help="run only the @smoke subset (PR gate)",
    required=False, takes_value=False, is_flag=True,
)
@angreal.argument(
    name="visual", long="visual",
    help="run the @visual pixel suite (light, dark and hyper) instead of the functional one",
    required=False, takes_value=False, is_flag=True,
)
@angreal.argument(
    name="update_baselines", long="update-baselines",
    help="with --visual: write new baseline images instead of asserting",
    required=False, takes_value=False, is_flag=True,
)
@angreal.argument(
    name="database_url", long="database-url",
    help=(
        "an empty PostgreSQL database for the run, on a Postgres of the caller; "
        "the lane does not make or drop it (default: a database of the run in the dev Postgres)"
    ),
    required=False,
)
def ui_e2e(
    smoke: bool = False,
    visual: bool = False,
    update_baselines: bool = False,
    database_url: str | None = None,
):
    try:
        named = named_database(database_url) if database_url else None
    except ValueError as error:
        print(f"angreal test ui-e2e: {error}", file=sys.stderr, flush=True)
        return 2
    return _ui_e2e(smoke, visual, update_baselines, named)


@test()
@angreal.command(
    name="ui-component",
    about="UI component tests — Playwright on the test pages, no server (CLOACINA-T-1533)",
    long_about=(
        "Runs the Playwright component tests in ui/e2e-component "
        "(ui/playwright.component.config.ts). Playwright starts `trunk serve` "
        "with the `e2e-fixtures` feature, which adds test pages such as "
        "/e2e/markdown. No server, database or docker."
    ),
    when_to_use=["changing a shared UI component (the Markdown component)", "the UI Checks CI job"],
    when_not_to_use=["testing pages against a real server (use `angreal test ui-e2e`)"],
)
def ui_component():
    print_section_header("UI component tests")
    if not (UI_DIR / "node_modules").exists():
        _run(["npm", "ci"], cwd=UI_DIR)
    _run(["npx", "playwright", "install", "chromium"], cwd=UI_DIR)
    _run(
        ["npx", "playwright", "test", "-c", "playwright.component.config.ts", "--reporter=list"],
        cwd=UI_DIR,
    )
    print_final_success("UI component tests passed")
    return 0
