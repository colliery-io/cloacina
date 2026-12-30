#!/usr/bin/env python3
"""A released artifact starts on a machine with no libpq (CLOACINA-T-1602).

The macOS `cloacinactl` binary and `cloaca` wheel of 0.15.0 loaded libpq from
the Homebrew folder of the machine that built them. The Linux binary needed
the libpq of the system. Each aborted at the start on a machine without it.

    python3 scripts/check_linked_libraries.py dist/cloacinactl-*.tar.gz

The check reads each program and library of a wheel (`.whl`) or of a release
archive (`.tar.gz`). It fails when one loads a library that is not in the
artifact and is not a part of each macOS or glibc system. It fails when
a Linux file needs a newer glibc than 2.28 (CLOACINA-T-1749). It also fails when
the artifact has a PostgreSQL client and does not have the license texts of
libpq and OpenSSL, or when that OpenSSL reads the certificates of the system
from a folder that is not `/etc/ssl`. The check needs `otool` for a macOS
artifact and `readelf` for a Linux artifact.

    python3 scripts/check_linked_libraries.py --start dist/cloacinactl-*.tar.gz

With `--start`, the script starts the artifact: `cloacinactl --version`, or
`import cloaca` in a new virtual environment. It fails when the machine has a
libpq, because the start then shows nothing.

Standard library only, and no network.
"""

from __future__ import annotations

import argparse
import glob
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

MACOS_SYSTEM = ("/usr/lib/", "/System/Library/")
# glibc and the unwinder of GCC. A manylinux wheel can need them too.
LINUX_SYSTEM = {
    "libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0", "librt.so.1",
    "libresolv.so.2",
    "libgcc_s.so.1", "ld-linux-x86-64.so.2", "ld-linux-aarch64.so.1",
}
# The oldest glibc on which a Linux file starts. The image of
# .github/scripts/build-on-old-glibc.sh has this one, and
# docs/src/content/docs/how-to/install.md names it.
OLDEST_GLIBC = (2, 28)
MACHO = (b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe")
ELF = b"\x7fELF"

# A text of libpq, and the text of OpenSSL that gives its configuration folder.
LIBPQ_TEXT = b"PGSSLROOTCERT"
OPENSSL_FOLDER = re.compile(rb'OPENSSLDIR: "([^"]*)"')
CERTIFICATE_FOLDER = b"/etc/ssl"
LICENSES = ("PostgreSQL.txt", "OpenSSL.txt")

# The places where a program with no path of its own finds a libpq, and the
# folders of Homebrew.
LIBPQ_PLACES = (
    "/opt/homebrew/opt/libpq/lib/libpq*", "/opt/homebrew/lib/**/libpq*",
    "/usr/local/opt/libpq/lib/libpq*", "/usr/local/lib/**/libpq*",
    "/usr/lib/**/libpq.so*", "/usr/lib64/**/libpq.so*", "/lib/**/libpq.so*",
)


def run(*command: str) -> str:
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def macos_libraries(otool: str, own: str = "") -> list[str]:
    """The libraries in the output of `otool -L`, less the name `own` that
    a library gives to itself (`otool -D`)."""
    names = [line.strip().split(" (compatibility", 1)[0]
             for line in otool.splitlines() if line.startswith("\t")]
    return [name for name in names if name != own]


def linux_libraries(readelf: str) -> tuple[list[str], list[str]]:
    """The libraries and the search folders in the output of `readelf -d`."""
    needed = re.findall(r"\(NEEDED\).*\[(.*)\]", readelf)
    paths = re.findall(r"\((?:RPATH|RUNPATH)\).*\[(.*)\]", readelf)
    return needed, [folder for path in paths for folder in path.split(":")]


def macos_faults(libraries: list[str], inside: set[str]) -> list[str]:
    """The libraries that a Mac can be without."""
    return [f"loads {name}" for name in libraries
            if not name.startswith(MACOS_SYSTEM)
            and not (name.startswith("@") and os.path.basename(name) in inside)]


def linux_faults(libraries: list[str], folders: list[str], inside: set[str]) -> list[str]:
    """The libraries that a glibc system can be without, and each search
    folder of the machine that built the file."""
    return ([f"loads {name}" for name in libraries
             if name not in LINUX_SYSTEM and name not in inside]
            + [f"searches the folder {folder}" for folder in folders
               if not folder.startswith("$ORIGIN")])


def glibc_faults(readelf: str) -> list[str]:
    """The glibc that the file needs, from the output of `readelf -V`, when
    it is newer than OLDEST_GLIBC."""
    versions = {tuple(map(int, version.split(".")))
                for version in re.findall(r"\bName: GLIBC_([0-9.]+)", readelf)}
    newest = max(versions, default=OLDEST_GLIBC)
    if newest <= OLDEST_GLIBC:
        return []
    return [f"needs glibc {'.'.join(map(str, newest))}, newer than "
            f"{'.'.join(map(str, OLDEST_GLIBC))}"]


def content_faults(content: bytes, inside: set[str]) -> list[str]:
    """The faults of a libpq and an OpenSSL that are a part of the file."""
    faults = []
    if LIBPQ_TEXT in content:
        faults += [f"has libpq, and the artifact has no licenses/{name}"
                   for name in LICENSES if name not in inside]
    faults += [f"has an OpenSSL that reads {folder.decode()}, not /etc/ssl"
               for folder in OPENSSL_FOLDER.findall(content) if folder != CERTIFICATE_FOLDER]
    return faults


def unpack(artifact: Path, folder: Path) -> None:
    if artifact.suffix == ".whl":
        with zipfile.ZipFile(artifact) as wheel:
            wheel.extractall(folder)
    else:
        with tarfile.open(artifact) as archive:
            archive.extractall(folder, filter="data")


def check(artifact: Path) -> list[str]:
    """The faults of one artifact."""
    with tempfile.TemporaryDirectory() as tmp:
        unpack(artifact, Path(tmp))
        files = [path for path in sorted(Path(tmp).rglob("*")) if path.is_file()]
        inside = {path.name for path in files}
        faults, programs = [], 0
        for path in files:
            content = path.read_bytes()
            if content.startswith(MACHO):
                own = run("otool", "-D", str(path)).splitlines()[-1]
                found = macos_faults(macos_libraries(run("otool", "-L", str(path)), own), inside)
            elif content.startswith(ELF):
                found = (linux_faults(*linux_libraries(run("readelf", "-d", str(path))), inside)
                         + glibc_faults(run("readelf", "-V", str(path))))
            else:
                continue
            programs += 1
            faults += [f"{artifact.name}: {path.relative_to(tmp)} {fault}"
                       for fault in found + content_faults(content, inside)]
        return faults if programs else [f"{artifact.name}: has no program and no library"]


def start(artifact: Path) -> list[str]:
    """Start one artifact with no variable of the caller."""
    with tempfile.TemporaryDirectory() as tmp:
        env = {"PATH": "/usr/bin:/bin", "HOME": tmp}
        if artifact.suffix == ".whl":
            python = f"{tmp}/venv/bin/python"
            commands = [
                [sys.executable, "-m", "venv", f"{tmp}/venv"],
                [python, "-m", "pip", "install", "--quiet", "--no-index", "--no-deps",
                 str(artifact.resolve())],
                # `DatabaseAdmin` is there only with the PostgreSQL backend.
                [python, "-c", "import cloaca; print('import cloaca:', cloaca.DatabaseAdmin)"],
            ]
        else:
            unpack(artifact, Path(tmp))
            commands = [[f"{tmp}/cloacinactl", "--version"]]
        for command in commands:
            result = subprocess.run(command, check=False, env=env, cwd=tmp,
                                    capture_output=True, text=True)
            if result.returncode != 0:
                return [f"{artifact.name}: {' '.join(command[1:])}: exit {result.returncode}: "
                        f"{result.stderr.strip()}"]
        print(f"{artifact.name}: {result.stdout.strip()}")
        return []


def machine_libpq() -> list[str]:
    return sorted({name for place in LIBPQ_PLACES for name in glob.glob(place, recursive=True)})


def main(arguments: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("artifacts", nargs="+", type=Path)
    parser.add_argument("--start", action="store_true",
                        help="start each artifact on this machine, which must have no libpq")
    options = parser.parse_args(arguments)
    faults = [f"this machine has {name}: remove it, then start the artifact"
              for name in machine_libpq()] if options.start else []
    if not faults:
        for artifact in options.artifacts:
            faults += start(artifact) if options.start else check(artifact)
    for fault in faults:
        print(f"FAIL {fault}")
    if faults:
        return 1
    print(f"OK {len(options.artifacts)} artifacts "
          + ("start" if options.start else "load only libraries of the system"))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
