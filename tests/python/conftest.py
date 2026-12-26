"""
New shared pytest configuration for Cloaca test harness rewrite.

This module implements the new fixture strategy to solve connection pool exhaustion:
- Single shared runner across tests to prevent PostgreSQL "too many clients" errors
- Registry cleanup between tests instead of runner recreation
- Selective isolation for tests that truly need it

Design principles:
1. Single connection pool shared across tests
2. Registry cleanup between tests to prevent workflow/task pollution
3. Fast cleanup avoiding slow runner.shutdown() calls
4. Selective isolation for critical tests
"""

import os
import signal
import tempfile
import threading
from contextlib import contextmanager

import pytest

# Global shared runner instance
_shared_runner = None
_runner_lock = threading.Lock()


def get_test_db_url():
    """Get appropriate database URL based on CLOACA_BACKEND env var."""
    # Use CLOACA_BACKEND env var to determine database, default to sqlite
    backend = os.environ.get("CLOACA_BACKEND", "sqlite").lower()

    if backend == "postgres":
        return os.environ.get(
            "CLOACINA_TEST_DATABASE_URL",
            "postgresql://cloacina:cloacina@localhost:15432/cloacina",
        )
    elif backend == "sqlite":
        # Create a temporary database file for SQLite
        with tempfile.NamedTemporaryFile(suffix='.db', delete=False) as tmp:
            db_path = tmp.name
        # No query params: they are not interpreted (WAL + busy_timeout are
        # applied as pragmas automatically) and pre-T-0912 they leaked into
        # the literal filename.
        return f"sqlite://{db_path}"
    else:
        raise ValueError(f"Unsupported backend: {backend}. Set CLOACA_BACKEND to 'sqlite' or 'postgres'.")




@pytest.fixture(scope="session")
def shared_runner():
    """
    Single shared runner for the entire test session.

    This prevents connection pool exhaustion by reusing the same connection pool
    across all tests. The runner is created once and shutdown at session end.
    """
    global _shared_runner

    with _runner_lock:
        if _shared_runner is None:
            print("DEBUG: Creating shared runner for session")

            import cloaca
            db_url = get_test_db_url()

            print(f"DEBUG: Creating shared runner with URL: {db_url}")
            _shared_runner = cloaca.DefaultRunner(db_url)
            print("DEBUG: Shared runner created successfully")

    yield _shared_runner

    # Cleanup at session end.
    #
    # CLOACI-I-0140: the old SIGALRM machinery here interrupted shutdown()
    # mid-join and ABANDONED it on timeout — leaving runtime threads alive
    # while the interpreter proceeded into finalization, which is the exact
    # teardown race behind the rotating CI segfaults. Shutdown is reliable
    # now (the runner also registers an atexit backstop that joins every
    # runtime thread before finalization), so: plain shutdown, no alarm,
    # never abandon a live runner.
    if _shared_runner is not None:
        print("DEBUG: Shutting down shared runner at session end")
        try:
            _shared_runner.shutdown()
            print("DEBUG: Shared runner shutdown completed")
        except Exception as e:  # noqa: BLE001 - cleanup is best-effort and only warns
            print(f"WARNING: Error during shared runner shutdown: {e}")

        _shared_runner = None


@pytest.fixture(scope="function")
def clean_runner(shared_runner):
    """
    Clean slate for each test using shared runner.

    Since tests are now isolated to single files and run separately,
    registry clearing may not be necessary. Testing without it.
    """
    print("DEBUG: Setting up clean runner (no registry clearing)")

    # Return the shared runner without clearing registries
    runner = shared_runner

    yield runner

    print("DEBUG: Cleaning up after test (no registry clearing)")


@pytest.fixture(scope="function")
def isolated_db():
    """
    Completely isolated database per test.

    For tests that need true isolation from shared state.
    Creates a new runner with fresh database connection.
    """
    print("DEBUG: Creating isolated database runner")

    import cloaca
    db_url = get_test_db_url()

    # Create isolated runner
    runner = cloaca.DefaultRunner(db_url)
    print("DEBUG: Isolated runner created")

    yield runner

    # Cleanup isolated runner
    print("DEBUG: Shutting down isolated runner")
    try:
        def timeout_handler(signum, frame):
            raise TimeoutError("Isolated runner shutdown timeout")

        signal.signal(signal.SIGALRM, timeout_handler)
        signal.alarm(5)  # 5 second timeout

        try:
            runner.shutdown()
            signal.alarm(0)
            print("DEBUG: Isolated runner shutdown completed")
        except TimeoutError:
            print("WARNING: Isolated runner shutdown timed out")
            signal.alarm(0)

    except Exception as e:  # noqa: BLE001 - cleanup is best-effort and only warns
        print(f"WARNING: Error during isolated runner shutdown: {e}")

    # Clean up database if SQLite
    if db_url.startswith("sqlite://"):
        db_path = db_url.split("://")[1].split("?")[0]
        if os.path.exists(db_path):
            try:
                os.unlink(db_path)
                print(f"DEBUG: Removed SQLite file: {db_path}")
            except Exception as e:  # noqa: BLE001 - cleanup is best-effort and only warns
                print(f"WARNING: Failed to remove SQLite file: {e}")


@pytest.fixture(scope="function")
def run_db_url():
    """The database URL of the backend under test, for a test that builds its
    own runner and reads the rows of its run. A SQLite file is removed after
    the test."""
    db_url = get_test_db_url()
    yield db_url
    if db_url.startswith("sqlite://"):
        db_path = db_url.split("://")[1].split("?")[0]
        if os.path.exists(db_path):
            os.unlink(db_path)


@contextmanager
def timeout_protection(seconds=15):
    """Context manager to protect against hanging operations."""
    def timeout_handler(signum, frame):
        raise TimeoutError(f"Operation timed out after {seconds} seconds")

    old_handler = signal.signal(signal.SIGALRM, timeout_handler)
    signal.alarm(seconds)

    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, old_handler)


# CLOACI-T-0910: RUST_LOG is set ONCE at import time — NEVER from a fixture.
# The old autouse fixture re-ran `os.environ[...] = ...` before EVERY test,
# i.e. setenv() racing the live runner's pool threads, whose libpq connection
# setup is getenv-heavy (krb5). glibc's getenv is unlocked, so that race
# segfaults — this was the rotating CI segfault class (symbolized core:
# SIGSEGV in __GI_getenv under PQconnectdb). Conftest imports before any
# runner exists, so setting it here is safe; respect an externally-set value.
#
# Standing rule: NO os.environ mutation anywhere in this suite after a runner
# has been created.
os.environ.setdefault('RUST_LOG', 'cloacina=debug,cloaca_backend=debug')


def pytest_sessionfinish(session, exitstatus):
    """Final cleanup at session end."""
    print("DEBUG: Test session finished, performing final cleanup")
    global _shared_runner

    # Ensure shared runner is cleaned up
    if _shared_runner is not None:
        print("DEBUG: Final shared runner cleanup")
        try:
            _shared_runner.shutdown()
        except Exception as e:  # noqa: BLE001 - cleanup is best-effort and only warns
            print(f"WARNING: Error in final shared runner cleanup: {e}")
        _shared_runner = None
