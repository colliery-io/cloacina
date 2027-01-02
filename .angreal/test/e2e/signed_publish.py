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
from harness.binaries import PACKAGE_TARGET_DIR, binary, build_binaries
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
    run,
    stop_process,
)
from harness.services import (
    SINGLE_TRUST,
    start_compiler,
    start_server,
    wait_compiler,
    wait_server,
)
from harness.signing import make_key, server_key_env
from harness.waits import wait_for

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

    server_env = server_key_env()

    try:
        server_proc = start_server(
            home, database.url, SERVER_BIND, BOOTSTRAP_KEY, SINGLE_TRUST, "--require-signatures", "--verbose",
            env=server_env,
        )
        wait_server(SERVER_BIND, server_proc)
        print("  ok: server up with --require-signatures")

        set_profile(home, SERVER_URL, BOOTSTRAP_KEY)
        cloacinactl(home, "tenant", "create", TENANT)
        print(f"  ok: tenant {TENANT} created")

        # The default compiler builds `public` only; a tenant's packages are
        # built by a compiler scoped to its schema.
        # It gets the builder key that the server keeps for the tenant, as the
        # Helm chart gives it.
        builder_key = home / "builder-key"
        run(
            [binary("cloacina-server"), "--database-url", database.url, "builder-key", "export",
             "--tenant", TENANT, "--output", str(builder_key)],
            env=server_env, quiet=True,
        )

        def compiler_up():
            proc = start_compiler(
                home, database.url, COMPILER_BIND, "--tenant-schema", TENANT, "--verbose",
                "--require-signatures", "--builder-key-file", str(builder_key),
            )
            wait_compiler(COMPILER_BIND, proc)
            return proc

        compiler_proc = compiler_up()
        print(f"  ok: compiler up for tenant {TENANT}")

        trusted_key, trusted_pub = make_key(home, "trusted-key")
        other_key, _ = make_key(home, "other-key")
        _tctl(home, "trusted-key", "add", "--pem-file", str(trusted_pub), "--name", "signed-e2e")
        _, out, _ = _tctl(home, "-o", "json", "trusted-key", "list")
        keys = json.loads(out)
        if len(keys) != 1 or keys[0].get("revoked"):
            raise AssertionError(f"expected one live trusted key for {TENANT}: {keys!r}")
        print(f"  ok: one trusted key added for {TENANT}")

        pkg_dir = stage_fixture(home, FIXTURE)

        # --- 1. no --sign: refused ----------------------------------------
        print("  publishing with no --sign (builds the package here; first run is a cold build)")
        result = _tctl(home, "package", "publish", str(pkg_dir), check=False, env=publish_env)
        _assert_refused(server_log_path, result, "signature_required", "accepts only signed packages")
        print("  ok: publish with no --sign refused: signature_required")

        # --- 2. a key the tenant does not trust: refused -------------------
        result = _tctl(
            home, "package", "publish", str(pkg_dir), "--sign", str(other_key),
            check=False, env=publish_env,
        )
        _assert_refused(server_log_path, result, "untrusted_signer", "no trusted key made the signature")
        print("  ok: publish signed by an untrusted key refused: untrusted_signer")

        stored = database.text(f"SELECT count(*) FROM {TENANT}.workflow_packages;")
        if stored != "0":
            raise AssertionError(f"a refused publish stored a package: {stored} rows")
        print("  ok: no package stored by the refused publishes")

        # --- 3. the trusted key: accepted, built, loaded, run ---------------
        _, out, _ = _tctl(
            home, "package", "publish", str(pkg_dir), "--sign", str(trusted_key),
            env=publish_env,
        )
        pkg_id = last_line(out)
        if len(pkg_id) < 32:
            raise AssertionError(f"publish --sign printed no package id: {out!r}")
        print(f"  ok: publish --sign accepted (package {pkg_id})")

        signatures = database.text(
            f"SELECT count(*) FROM {TENANT}.catalog_versions "
            "WHERE octet_length(author_signature) = 64;"
        )
        if signatures != "1":
            raise AssertionError(f"expected one signed version in {TENANT}: {signatures}")
        print(f"  ok: the signature is stored in {TENANT}'s catalog")

        require_build(home, pkg_id, timeout_s=900.0, interval_s=2.0, check=False, tenant=TENANT)
        builds = database.text(
            f"SELECT count(*) FROM {TENANT}.catalog_versions "
            "WHERE active AND jsonb_array_length(entry::jsonb -> 'builds') = 1;"
        )
        if builds != "1":
            raise AssertionError(f"expected one active version with a build in {TENANT}: {builds}")
        print("  ok: the tenant's compiler built the package; the catalog has the build")

        # The run is accepted once the tenant's runner has loaded the
        # package; with --require-signatures that load verifies the
        # signature against the tenant's trusted key.
        exec_id = run_workflow(home, WORKFLOW, timeout_s=180.0, tenant=TENANT)
        print(f"  ok: the tenant's runner loaded the workflow; execution {exec_id}")
        status = wait_execution(home, exec_id, timeout_s=120.0, check=False, tenant=TENANT)
        if status != "Completed":
            raise AssertionError(f"execution {exec_id} ended in {status!r}, expected Completed")

        tasks = request_json(
            "GET", f"{SERVER_URL}/v1/tenants/{TENANT}/executions/{exec_id}/tasks", BOOTSTRAP_KEY
        )["tasks"]
        if [t.get("status") for t in tasks] != ["Completed"]:
            raise AssertionError(f"expected one Completed task: {tasks!r}")
        ctx = json.loads(
            database.text(
                f"SELECT c.value FROM {TENANT}.contexts c "
                f"JOIN {TENANT}.workflow_executions we ON we.context_id = c.id "
                f"WHERE we.id = '{exec_id}';"
            )
        )
        if ctx.get("compiler_e2e_happy_ran") is not True:
            raise AssertionError(f"the task's output is not in the run's context: {ctx!r}")
        print("  ok: execution Completed; the task wrote its output (compiler_e2e_happy_ran)")

        # --- 4. a revoke between the upload and the build: not built ---------
        stop_process(compiler_proc)
        next_version = stage_fixture(home, FIXTURE, version="0.2.0", suffix="-next")
        _, out, _ = _tctl(
            home, "package", "publish", str(next_version), "--sign", str(trusted_key),
            env=publish_env,
        )
        refused_id = last_line(out)
        _tctl(home, "trusted-key", "revoke", keys[0]["id"], "--force")
        compiler_proc = compiler_up()
        row = f"{TENANT}.workflow_packages WHERE id = '{refused_id}';"
        wait_for(
            "the compiler to refuse the package",
            lambda: database.text(f"SELECT build_status FROM {row}") == "failed",
            timeout_s=60.0,
        )
        reason = database.text(f"SELECT build_error FROM {row}")
        if "revoked" not in reason:
            raise AssertionError(f"the build failed for a different reason: {reason}")
        print("  ok: the compiler builds no package of a revoked author")

        # Two starts of the compiler: the tenant still has the key of the server
        # only.
        listed = run(
            [binary("cloacina-server"), "--database-url", database.url, "builder-key", "list",
             "--tenant", TENANT],
            capture=True,
        ).stdout.splitlines()
        if len(listed) != 1 or " current " not in listed[0]:
            raise AssertionError(f"expected one builder key for {TENANT}: {listed}")
        print("  ok: one builder key after two starts of the compiler")

        print_final_success("package signing e2e")
    except BaseException:
        print_log_tails(server_log_path, compiler_log_path)
        raise
    finally:
        stop_process(compiler_proc)
        stop_process(server_proc)
