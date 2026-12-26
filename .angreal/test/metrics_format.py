"""
test metrics-format — scrape /metrics from a live cloacina-server *and*
cloacina-compiler, validate both exposition outputs with
`promtool check metrics` (CLOACINA-T-0536 + CLOACINA-T-0591).
"""

import shutil
import signal
import subprocess
import urllib.request

import angreal  # type: ignore
from harness.binaries import build_binaries
from harness.output import flush_each_line
from harness.paths import REPO_ROOT
from harness.postgres import run_database
from harness.processes import stop_process
from harness.services import (
    SINGLE_TRUST,
    start_compiler,
    start_server,
    wait_compiler,
    wait_server,
)

test = angreal.command_group(name="test", about="Cloacina test suites (unit, integration, e2e, soak)")


@test()
@angreal.command(
    name="metrics-format",
    about="scrape /metrics from a live cloacina-server and validate with promtool (T-0536)",
    when_to_use=["CI validation", "after adding or renaming a Prometheus metric", "release gating"],
    when_not_to_use=["normal development iteration where no metrics code changed"],
)
def metrics_format():
    """Boot cloacina-server, scrape /metrics, pipe it through `promtool check metrics`.

    Relies on Postgres being reachable via the local docker-compose stack (same
    fixture as test soak server). Requires `promtool` on PATH — see the
    Prometheus release binaries if not installed.
    """
    flush_each_line()

    promtool = shutil.which("promtool")
    if not promtool:
        print("promtool not found on PATH.")
        print("  Install from https://prometheus.io/download/ and try again.")
        return 1

    build_binaries("cloacina-server", "cloacina-compiler")

    with run_database("metrics-format") as database:
        return _scrape_both(promtool, database.url)


def _scrape_both(promtool, db_url) -> int:
    """Boot the server and the compiler on `db_url`, and validate the metrics
    of each one. Returns the exit code of the lane."""
    home = REPO_ROOT / "target" / "metrics-format-check"
    if home.exists():
        shutil.rmtree(home)
    home.mkdir(parents=True)

    def scrape_and_validate(url: str, label: str) -> int:
        print(f"Scraping {label} /metrics from {url}...")
        try:
            with urllib.request.urlopen(url, timeout=5) as resp:
                if resp.status != 200:
                    print(f"{label} /metrics returned {resp.status}")
                    return 1
                body = resp.read()
        except Exception as e:
            print(f"Failed to scrape {label} /metrics: {e}")
            return 1

        print(f"Running promtool on {len(body)} bytes from {label}...")
        promtool_proc = subprocess.run(
            [promtool, "check", "metrics"],
            input=body,
            capture_output=True,
            check=False,
        )
        if promtool_proc.stdout:
            print(promtool_proc.stdout.decode(errors="replace"))
        if promtool_proc.stderr:
            print(promtool_proc.stderr.decode(errors="replace"))
        if promtool_proc.returncode != 0:
            print(f"{label} /metrics: promtool reported exposition format problems.")
            return promtool_proc.returncode
        print(f"{label} /metrics passes promtool check.")
        return 0

    server_proc = None
    compiler_proc = None
    try:
        print("Starting server...")
        server_proc = start_server(
            home, db_url, "127.0.0.1:18181", "clk_metrics_format_check_dummy_key_000000000", SINGLE_TRUST
        )
        wait_server("127.0.0.1:18181", server_proc)

        rc = scrape_and_validate("http://127.0.0.1:18181/metrics", "server")
        if rc != 0:
            return rc

        # Compiler endpoint (CLOACINA-T-0591). Shares the postgres fixture
        # with the server; binds on a separate port so both /metrics
        # endpoints are independently scrapeable.
        compiler_home = REPO_ROOT / "target" / "metrics-format-check-compiler"
        if compiler_home.exists():
            shutil.rmtree(compiler_home)
        compiler_home.mkdir(parents=True)
        print("Starting compiler...")
        compiler_proc = start_compiler(compiler_home, db_url, "127.0.0.1:18182")
        wait_compiler("127.0.0.1:18182", compiler_proc, timeout_s=30.0)

        rc = scrape_and_validate("http://127.0.0.1:18182/metrics", "compiler")
        if rc != 0:
            return rc

        print("Both /metrics endpoints pass promtool check.")
        return 0
    finally:
        for proc in (compiler_proc, server_proc):
            stop_process(proc, sig=signal.SIGINT)
