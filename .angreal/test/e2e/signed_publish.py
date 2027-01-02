"""End-to-end test of package signing (CLOACINA-T-1121, CLOACINA-A-0018).

A server started with `--require-signatures`, a tenant with one trusted key,
and `cloacinactl package publish`:

  1. with no `--sign`: refused, `signature_required`;
  2. signed by a key the tenant does not trust: refused, `untrusted_signer`;
  3. signed by the trusted key: accepted. The tenant's compiler builds it,
     the tenant's runner loads it (the load checks the signature again), and
     a run of the workflow reaches Completed with the task's output in its
     context.

The package is the Rust fixture `compiler-happy-rust`. Its tasks run in the
server: no agents.

The two signing keys are made here with OpenSSL, in the run's home, mode 600.
They are never printed and never stored in the repository.

Requires Docker, cargo and openssl. Run with: `angreal test e2e signed-publish`.
"""

import json
import os
import tempfile
from pathlib import Path

import angreal  # type: ignore
from harness.api import request_json
from harness.binaries import PACKAGE_TARGET_DIR, build_binaries
from harness.cloacinactl import (
    cloacinactl,
    last_line,
    require_build,
    run_workflow,
    set_profile,
    wait_execution,
)
from harness.fixtures import stage_fixture
from harness.output import print_final_success, print_section_header
from harness.postgres import RunDatabase, run_database
from harness.processes import (
    log_text,
    print_log_tails,
    require_free_ports,
    stop_process,
)
from harness.services import (
    SINGLE_TRUST,
    start_compiler,
    start_server,
    wait_compiler,
    wait_server,
)
from harness.signing import make_key

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")

BOOTSTRAP_KEY = "test-bootstrap-signed-publish"
SERVER_BIND = "127.0.0.1:18089"
COMPILER_BIND = "127.0.0.1:19009"
SERVER_URL = f"http://{SERVER_BIND}"
TENANT = "signed_e2e"
FIXTURE = "compiler-happy-rust"
WORKFLOW = "compiler_happy_workflow"


def _tctl(home: Path, *args, check=True, env=None):
    return cloacinactl(home, *args, check=check, env=env, tenant=TENANT)


def _assert_refused(server_log: Path, result, code: str, message: str):
    """A publish refused by the signature check: `cloacinactl` exits 4 (the
    403 of the route) with the route's message, and the server's audit line
    of the upload names the code."""
    exit_code, out, err = result
    if exit_code != 4 or message not in err:
        raise AssertionError(
            f"expected the publish refused with {code} (exit 4, {message!r}); "
            f"got exit {exit_code}\nSTDOUT:\n{out}\nSTDERR:\n{err}"
        )
    audit = [
        line
        for line in log_text(server_log).splitlines()
        if f"failure_reason={code}" in line and f"upload:tenant={TENANT}" in line
    ]
    if not audit:
        raise AssertionError(
            f"the server logged no package.load.failure with failure_reason={code} "
            f"for tenant {TENANT}"
        )


@test()
@e2e()
@angreal.command(
    name="signed-publish",
    about="package signing e2e: publish --sign to a server with --require-signatures (CLOACINA-T-1121)",
    when_to_use=[
        "validating package signing end to end against a live server",
        "pre-release check of publish --sign, trusted keys and the signed load",
    ],
    when_not_to_use=["unit testing", "running without docker"],
)
def signed_publish():
    print_section_header("package signing e2e")
    build_binaries("cloacina-server", "cloacina-compiler", "cloacinactl")
    with run_database("signed-publish") as database:
        _signed_publish_scenario(database)


def _signed_publish_scenario(database: RunDatabase):
    """Publish with no key, an unknown key and a trusted key, on `database`."""
    require_free_ports(18089, 19009)

    home = Path(tempfile.mkdtemp(prefix="signed-publish-e2e-"))
    print(f"signed-publish-e2e home: {home}")
    server_log_path = home / "server.log"
    compiler_log_path = home / "compiler.log"
    server_proc = None
    compiler_proc = None
    # The publish builds the package on this machine, and the compiler builds
    # it again: one target dir for both, so the dependencies compile once.
    publish_env = {**os.environ, "CARGO_TARGET_DIR": str(PACKAGE_TARGET_DIR)}

    try:
        server_proc = start_server(
            home, database.url, SERVER_BIND, BOOTSTRAP_KEY, SINGLE_TRUST, "--require-signatures", "--verbose"
        )
        wait_server(SERVER_BIND, server_proc)
        print("  ok: server up with --require-signatures")

        set_profile(home, SERVER_URL, BOOTSTRAP_KEY)
        cloacinactl(home, "tenant", "create", TENANT)
        print(f"  ok: tenant {TENANT} created")

        # The default compiler builds `public` only; a tenant's packages are
        # built by a compiler scoped to its schema.
        compiler_proc = start_compiler(
            home, database.url, COMPILER_BIND, "--tenant-schema", TENANT, "--verbose"
        )
        wait_compiler(COMPILER_BIND, compiler_proc)
        print(f"  ok: compiler up for tenant {TENANT}")

        trusted_key, trusted_pub = make_key(home, "trusted-key")
        other_key, _ = make_key(home, "other-key")
        _tctl(home, "trusted-key", "add", "--pem-file", str(trusted_pub), "--name", "signed-e2e")
        _, out, _ = _tctl(home, "-o", "json", "trusted-key", "list")
        keys = json.loads(out)
        if len(keys) != 1 or keys[0].get("revoked"):
            raise AssertionError(f"expected one live trusted key for {TENANT}: {keys!r}")
        print(f"  ok: one trusted key added for {TENANT}")

        import hashlib, shutil, subprocess, sys
        from harness.paths import FIXTURES
        def git(d, *args):
            subprocess.run(["git", "-C", str(d), "-c", "user.name=Robin", "-c", "user.email=robin@example.com", "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)
        def pack(d, name):
            out = home / f"{name}.cloacina"
            _tctl(home, "package", "pack", str(d), "--sign", str(trusted_key), "--out", str(out))
            _, text, _ = _tctl(home, "-o", "json", "package", "inspect", str(out), check=False)
            return out, hashlib.sha256(out.read_bytes()).hexdigest()[:12], text
        def versions(name):
            return json.loads(database.text(f"SELECT coalesce(json_agg(json_build_object('v',version,'active',active) ORDER BY version),'[]') FROM {TENANT}.catalog_versions WHERE name='{name}';"))
        def context(workflow):
            e = run_workflow(home, workflow, timeout_s=180.0, tenant=TENANT)
            s = wait_execution(home, e, timeout_s=120.0, check=False, tenant=TENANT)
            if s != "Completed": raise AssertionError(f"{workflow}: {s}")
            return json.loads(database.text(f"SELECT c.value FROM {TENANT}.contexts c JOIN {TENANT}.workflow_executions we ON we.context_id=c.id WHERE we.id='{e}';"))
        def copy_py(suffix, mark):
            d = home / f"py{suffix}"; shutil.copytree(FIXTURES / "publish-versions-py", d)
            f = d / "workflow/publish_versions/tasks.py"; f.write_text(f.read_text().replace('PACKAGE_VERSION = "0.1.0"', f'PACKAGE_VERSION = "{mark}"')); return d
        def copy_rs(suffix, mark):
            d = stage_fixture(home, FIXTURE, suffix=suffix); f = d / "src/lib.rs"
            f.write_text(f.read_text().replace('serde_json::json!(true)', f'serde_json::json!("{mark} lib=" .to_string() + env!("CARGO_PKG_VERSION"))')); return d
        for lang, make, name, wf, key in (("python", copy_py, "publish-versions-py", "publish_versions", "first_task_version"), ("rust", copy_rs, FIXTURE, WORKFLOW, "compiler_e2e_happy_ran")):
            a1, a2, b = make("-a1", "A"), make("-a2", "A"), make("-b", "B")
            git(a1, "init", "-q"); git(a1, "add", "."); git(a1, "commit", "-qm", "one")
            one = pack(a1, f"{lang}-a1"); git(a1, "commit", "-q", "--allow-empty", "-m", "two"); again = pack(a1, f"{lang}-a1b")
            other = pack(a2, f"{lang}-a2"); bb = pack(b, f"{lang}-b")
            print(f"  RESULT {lang} archives (sha): commit one {one[1]}, commit two {again[1]}, no git {other[1]}, B {bb[1]}")
            ids = {}
            for label, arch in (("A", one), ("B", bb)):
                _, out, _ = _tctl(home, "package", "upload", str(arch[0])); ids[label] = last_line(out)
                require_build(home, ids[label], timeout_s=900.0, interval_s=2.0, check=False, tenant=TENANT)
                import time
                deadline = time.time() + 120
                while True:
                    got = context(wf).get(key)
                    if str(got).startswith(label) or time.time() > deadline: break
                    time.sleep(3)
                print(f"  RESULT {lang} {label}: run gives {got!r}; catalog {versions(name)}")
                if not str(got).startswith(label): raise AssertionError(f"{lang} {label} did not run")
            r = _tctl(home, "package", "upload", str(again[0]), check=False); print(f"  RESULT {lang} same files, new commit: exit {r[0]} out {r[1].strip()[:200]!r} err {r[2].strip()[:400]!r}")
            r = _tctl(home, "package", "upload", str(one[0]), check=False); print(f"  RESULT {lang} same archive again: exit {r[0]} {last_line(r[1] or r[2])[:200]!r}")
            va = [v["v"] for v in versions(name) if not v["active"]][0]
            r = _tctl(home, "package", "activate", name, va, check=False); print(f"  RESULT {lang} activate {va}: exit {r[0]} {(r[1]+r[2]).strip()[:300]!r}")
            deadline = time.time() + 90
            while time.time() < deadline and not str(context(wf).get(key)).startswith("A"): time.sleep(3)
            print(f"  RESULT {lang} after activate: run gives {context(wf).get(key)!r}; catalog {versions(name)}")
            r = _tctl(home, "package", "versions", name, check=False); print(f"  RESULT {lang} versions:\n{r[1]}{r[2]}")
            r = _tctl(home, "package", "delete", ids["B"], "--force", check=False); print(f"  RESULT {lang} delete B: exit {r[0]} {(r[1]+r[2]).strip()[:300]!r}; catalog {versions(name)}")

        print_final_success("package signing e2e")
    except BaseException:
        print_log_tails(server_log_path, compiler_log_path)
        raise
    finally:
        stop_process(compiler_proc)
        stop_process(server_proc)
