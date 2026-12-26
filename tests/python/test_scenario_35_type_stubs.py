"""
Scenario 35: the type stubs of cloaca (CLOACINA-T-1584).

The wheel holds `cloaca/__init__.pyi` and `cloaca/py.typed`. This file checks
that the stubs agree with the built module:

- mypy `stubtest` compares each name of the module with the stub. A public
  name with no stub, or a signature that differs, fails it.
- `mypy --strict` checks a small program that uses the public API
  (`type_stubs/example_usage.py`).

No database connection is needed.
"""

import importlib.util
import pathlib
import subprocess
import sys

import pytest

TYPING_DIR = pathlib.Path(__file__).parent / "type_stubs"

# The classes that only a wheel with the `postgres` feature has.
POSTGRES_ONLY = ["cloaca.DatabaseAdmin", "cloaca.TenantConfig", "cloaca.TenantCredentials"]


def _run(args, cwd):
    return subprocess.run(
        [sys.executable, "-m", *args],
        cwd=str(cwd),
        capture_output=True,
        text=True,
        check=False,
    )


def test_the_wheel_has_the_stub_and_the_marker():
    spec = importlib.util.find_spec("cloaca")
    assert spec is not None and spec.submodule_search_locations
    package = pathlib.Path(list(spec.submodule_search_locations)[0])
    assert (package / "__init__.pyi").is_file(), "the wheel has no cloaca/__init__.pyi"
    assert (package / "py.typed").is_file(), "the wheel has no cloaca/py.typed"


@pytest.mark.timeout(300)
def test_stubtest_finds_no_difference(tmp_path):
    import cloaca

    allowlists = [str(TYPING_DIR / "stubtest_allowlist.txt")]
    if not hasattr(cloaca, "DatabaseAdmin"):
        extra = tmp_path / "no_postgres_allowlist.txt"
        # The stub `__all__` names them too.
        extra.write_text("\n".join(POSTGRES_ONLY + ["cloaca.__all__"]) + "\n")
        allowlists.append(str(extra))
    args = ["mypy.stubtest", "cloaca", "--ignore-unused-allowlist"]
    for allowlist in allowlists:
        args += ["--allowlist", allowlist]
    result = _run(args, tmp_path)
    assert result.returncode == 0, result.stdout + result.stderr


@pytest.mark.timeout(300)
def test_mypy_strict_accepts_the_example(tmp_path):
    result = _run(
        ["mypy", "--strict", "--no-incremental", str(TYPING_DIR / "example_usage.py")],
        tmp_path,
    )
    assert result.returncode == 0, result.stdout + result.stderr
