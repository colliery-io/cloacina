"""The service binaries of this checkout: cloacina-server, cloacina-compiler,
cloacina-agent and cloacinactl."""

from __future__ import annotations

import os
import subprocess

from .paths import REPO_ROOT

# The cargo profile of the binaries: `debug`, or `release` for the manual
# measurement job (CLOACINA-T-1132).
PROFILE = os.environ.get("CLOACINA_E2E_PROFILE", "debug")
PROFILE_ARGS = ["--release"] if PROFILE == "release" else []
# The compiler compiles the packages of each lane in this folder, so the
# dependencies compile once.
PACKAGE_TARGET_DIR = REPO_ROOT / "target" / "compiler-e2e-cache"


def binary(name: str) -> str:
    """The path of a binary. It need not be there yet."""
    return str(REPO_ROOT / "target" / PROFILE / name)


def prebuilt_binaries(*names: str) -> bool:
    """True when the job got the binaries from one build job (CLOACINA-T-1374).

    In CI the job `Debug Binaries` builds the service binaries one time for a
    run. A job that downloads them sets `CLOACINA_PREBUILT_BINARIES=1`, and a
    task then does not run `cargo build` for them. A name that is not in
    `target/debug/` stops the task. Without the variable this returns False
    and the task builds, as on a development machine.
    """
    if os.environ.get("CLOACINA_PREBUILT_BINARIES") != "1" or PROFILE != "debug":
        return False
    missing = [name for name in names if not os.path.isfile(binary(name))]
    if missing:
        raise RuntimeError(f"CLOACINA_PREBUILT_BINARIES=1, but target/{PROFILE} has no {', '.join(missing)}")
    print(f"Prebuilt binaries (no cargo build): {', '.join(names)}", flush=True)
    return True


def build_binaries(*names: str) -> None:
    """Build the named binaries, or take the prebuilt ones.

    `--bin` and no `-p`: cargo takes the features of the whole workspace, as
    in the release images. So the binaries share one compile of cloacina, and
    a binary is the same alone and with the others (CLOACINA-T-1671).
    """
    if prebuilt_binaries(*names):
        return
    print(f"Building {' + '.join(names)} ({PROFILE})...", flush=True)
    bins = [arg for name in names for arg in ("--bin", name)]
    subprocess.run(["cargo", "build", *PROFILE_ARGS, *bins], cwd=REPO_ROOT, check=True)


def compiler_cargo_flags() -> list[str]:
    """The arguments of `cloacina-compiler` for a library build with the
    profile of the binaries. The plugin wire format is JSON in a debug build
    and bincode in a release build, and the server must read it."""
    return [f"--cargo-flags-replace={flag}" for flag in ("build", *PROFILE_ARGS, "--lib")]
