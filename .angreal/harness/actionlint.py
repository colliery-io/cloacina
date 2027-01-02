"""actionlint on `.github/workflows`, with shellcheck on the `run:` scripts.

    python3 -I .angreal/harness/actionlint.py

The two programs have a pinned version and a checksum for each platform. The
first run downloads them into `target/tools/`. To take a new version, change
`VERSION` and the checksums: actionlint publishes `checksums.txt` with each
release, and GitHub shows the SHA-256 of each file of a shellcheck release.

It needs no angreal and no package.
"""

from __future__ import annotations

import hashlib
import io
import os
import platform
import subprocess
import sys
import tarfile
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
TOOLS = REPO_ROOT / "target" / "tools"


@dataclass(frozen=True)
class Tool:
    """One program in a release archive. `files` has, for each (system,
    machine), the end of the archive name and the SHA-256 of the archive."""

    name: str
    version: str
    url: str
    member: str
    files: dict[tuple[str, str], tuple[str, str]]


ACTIONLINT = Tool(
    name="actionlint",
    version="1.7.12",
    url="https://github.com/rhysd/actionlint/releases/download/v{version}/actionlint_{version}_{file}",
    member="actionlint",
    files={
        ("Darwin", "arm64"): (
            "darwin_arm64.tar.gz", "aba9ced2dee8d27fecca3dc7feb1a7f9a52caefa1eb46f3271ea66b6e0e6953f"),
        ("Darwin", "x86_64"): (
            "darwin_amd64.tar.gz", "5b44c3bc2255115c9b69e30efc0fecdf498fdb63c5d58e17084fd5f16324c644"),
        ("Linux", "aarch64"): (
            "linux_arm64.tar.gz", "325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6"),
        ("Linux", "x86_64"): (
            "linux_amd64.tar.gz", "8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8"),
    },
)
SHELLCHECK = Tool(
    name="shellcheck",
    version="0.12.0",
    url="https://github.com/koalaman/shellcheck/releases/download/v{version}/shellcheck-v{version}.{file}",
    member="shellcheck-v{version}/shellcheck",
    files={
        ("Darwin", "arm64"): (
            "darwin.aarch64.tar.gz", "c014f7e5f766d68c9ce6f2cd322f8c2b7e531dc7ad7f008b30ec76b6d606a307"),
        ("Darwin", "x86_64"): (
            "darwin.x86_64.tar.gz", "5d7d970bb3b1f4bbc085bb832931732628969873df9e13678cd0204ab540fc65"),
        ("Linux", "aarch64"): (
            "linux.aarch64.tar.gz", "67c620344c90f87fe229844d537bc45499c9e6bb93efeb136d0ccf05b6f51aed"),
        ("Linux", "x86_64"): (
            "linux.x86_64.tar.gz", "11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e"),
    },
)


def _download(url: str) -> bytes:
    sys.path.insert(0, str(REPO_ROOT / "scripts"))
    from fetch_retry import fetch

    return fetch(url).body


def program(tool: Tool, folder: Path = TOOLS, get=_download) -> Path:
    """The path of `tool` in its pinned version. Downloads it when it is not
    there. Raises a RuntimeError for a platform with no pin, and for an archive
    with a different checksum."""
    machine = (platform.system(), platform.machine())
    if machine not in tool.files:
        raise RuntimeError(f"{tool.name} {tool.version} has no pinned file for {' '.join(machine)}")
    file, sha256 = tool.files[machine]
    path = folder / f"{tool.name}-{tool.version}"
    if path.exists():
        return path
    url = tool.url.format(version=tool.version, file=file)
    archive = get(url)
    found = hashlib.sha256(archive).hexdigest()
    if found != sha256:
        raise RuntimeError(f"{url} has the SHA-256 {found}, not {sha256}")
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        content = tar.extractfile(tar.getmember(tool.member.format(version=tool.version))).read()
    folder.mkdir(parents=True, exist_ok=True)
    # Renamed when it is complete: two runs can start at the same time.
    part = folder / f"{path.name}.{os.getpid()}"
    part.write_bytes(content)
    part.chmod(0o755)
    part.replace(path)
    return path


def lint(files: tuple[str, ...] = ()) -> int:
    """Run actionlint on `files`, or on each workflow. Gives its exit code."""
    command = [str(program(ACTIONLINT)), "-shellcheck", str(program(SHELLCHECK)),
               # No step has Python as its shell.
               "-pyflakes", "", *files]
    code = subprocess.run(command, cwd=REPO_ROOT, check=False).returncode
    if code == 0:
        print(f"actionlint {ACTIONLINT.version}: no findings")
    return code


if __name__ == "__main__":
    sys.exit(lint())
