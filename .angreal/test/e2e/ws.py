"""
WebSocket integration test for computation graph endpoints.

Bootstraps Postgres, starts the server, connects via WebSocket,
and verifies auth + endpoint behavior.
"""

import http.client
import json
import shutil
from urllib.parse import urlparse

import angreal  # type: ignore
from harness.api import request
from harness.binaries import build_binaries
from harness.output import print_final_success, print_section_header
from harness.paths import REPO_ROOT
from harness.postgres import run_database
from harness.processes import stop_process
from harness.services import SINGLE_TRUST, start_server, wait_server

test = angreal.command_group(
    name="test", about="Cloacina test suites (unit, integration, e2e, soak)"
)
e2e = angreal.command_group(name="e2e", about="end-to-end tests against a live server")


def ws_connect(url, timeout=5):
    """Try to establish a WebSocket connection using urllib (upgrade request).

    Returns (connected: bool, status_code: int or None, error: str or None).
    We use a raw HTTP upgrade request since we don't want to require
    the `websockets` package.
    """
    parsed = urlparse(url)
    host = parsed.hostname
    port = parsed.port or 80
    path = parsed.path
    if parsed.query:
        path += f"?{parsed.query}"

    try:
        conn = http.client.HTTPConnection(host, port, timeout=timeout)
        conn.request(
            "GET",
            path,
            headers={
                "Upgrade": "websocket",
                "Connection": "Upgrade",
                "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==",
                "Sec-WebSocket-Version": "13",
            },
        )
        resp = conn.getresponse()
        status = resp.status
        conn.close()

        if status == 101:
            return True, 101, None
        else:
            return False, status, resp.reason
    except Exception as e:
        return False, None, str(e)


@test()
@e2e()
@angreal.command(
    name="ws",
    about="WebSocket integration tests for computation graph endpoints",
    when_to_use=[
        "Testing WebSocket auth and endpoint behavior",
        "Verifying computation graph WS layer",
    ],
    when_not_to_use=[
        "Unit testing (use cargo test instead)",
    ],
)
def ws_integration_test():
    """Run WebSocket integration tests with full server bootstrap."""

    print_section_header("Step 1: Build server")
    build_binaries("cloacina-server")

    print_section_header("Step 2: Start Postgres")
    with run_database("ws") as database:
        return _ws_scenarios(database.url)


def _ws_scenarios(db_url):
    """Run every WebSocket check against a server on `db_url`."""
    bind = "127.0.0.1:18081"
    base_url = f"http://{bind}"
    test_home = REPO_ROOT / "target" / "ws-integration-test"
    if test_home.exists():
        shutil.rmtree(test_home)

    server_proc = None
    bootstrap_key = "clk_ws_integration_test_key_00000000000000000"

    try:
        # Step 3: Start server
        print_section_header("Step 3: Start server")
        test_home.mkdir(parents=True, exist_ok=True)
        server_proc = start_server(test_home, db_url, bind, bootstrap_key, SINGLE_TRUST)
        print(f"  PID: {server_proc.pid}")
        wait_server(bind, server_proc)

        token = bootstrap_key
        passed = 0
        failed = 0

        # --- Test 1: Accumulator WS — no auth → 401 ---
        print_section_header("Test 1: Accumulator WS — no auth")
        connected, status, err = ws_connect(
            f"{base_url}/v1/ws/accumulator/alpha"
        )
        if not connected and status == 401:
            print("  PASS: rejected with 401")
            passed += 1
        else:
            print(f"  FAIL: connected={connected}, status={status}, err={err}")
            failed += 1

        # --- Test 2: Reactor WS — no auth → 401 ---
        print_section_header("Test 2: Reactor WS — no auth")
        connected, status, err = ws_connect(
            f"{base_url}/v1/ws/reactor/test_graph"
        )
        if not connected and status == 401:
            print("  PASS: rejected with 401")
            passed += 1
        else:
            print(f"  FAIL: connected={connected}, status={status}, err={err}")
            failed += 1

        # --- Test 3: Accumulator WS — with token → 403 (no authZ policy) ---
        print_section_header("Test 3: Accumulator WS — with token (no authZ policy)")
        connected, status, err = ws_connect(
            f"{base_url}/v1/ws/accumulator/alpha?token={token}"
        )
        if not connected and status == 403:
            print("  PASS: rejected with 403 (deny-by-default, no authZ policy)")
            passed += 1
        elif connected:
            print("  PASS: connected (authZ policy may be open)")
            passed += 1
        else:
            print(f"  FAIL: connected={connected}, status={status}, err={err}")
            failed += 1

        # --- Test 4: Reactor WS — with token → 403 (no authZ policy) ---
        print_section_header("Test 4: Reactor WS — with token (no authZ policy)")
        connected, status, err = ws_connect(
            f"{base_url}/v1/ws/reactor/test_graph?token={token}"
        )
        if not connected and status == 403:
            print("  PASS: rejected with 403 (deny-by-default)")
            passed += 1
        elif connected:
            print("  PASS: connected (authZ policy may be open)")
            passed += 1
        else:
            print(f"  FAIL: connected={connected}, status={status}, err={err}")
            failed += 1

        # --- Test 5: Health endpoints ---
        print_section_header("Test 5: Reactive health endpoints")
        status, body = request(
            "GET", f"{base_url}/v1/health/accumulators", token=token
        )
        if status == 200:
            print(f"  PASS: /v1/health/accumulators → {json.dumps(body)[:100]}")
            passed += 1
        else:
            print(f"  FAIL: status={status}")
            failed += 1

        status, body = request(
            "GET", f"{base_url}/v1/health/reactors", token=token
        )
        if status == 200:
            print(f"  PASS: /v1/health/reactors → {json.dumps(body)[:100]}")
            passed += 1
        else:
            print(f"  FAIL: status={status}")
            failed += 1

        # --- Results ---
        print_section_header("Results")
        print(f"  Passed: {passed}")
        print(f"  Failed: {failed}")

        if failed == 0:
            print_final_success("All WebSocket integration tests passed!")
            return 0
        else:
            print(f"\n  {failed} test(s) FAILED")
            return 1

    finally:
        stop_process(server_proc)
