#!/usr/bin/env python3
"""The skeleton of a cargo workspace, for the prebuilt CI images (CLOACINA-T-1374).

A skeleton has the manifests and the lock file of a workspace, and an empty
source file for each target. cargo builds the same third-party crates from it
as from the real sources, with the same features. A change to a source file
does not change the skeleton. Thus the skeleton is the input of an image that
holds compiled dependencies:

  - its content gives the tag of the image, and
  - the image is built from it, so the build does not compile our crates.

Usage:
  skeleton.py <checkout> <out> [--extra <path>]...   write the skeleton
  skeleton.py <checkout> --hash [--extra <path>]...  print its sha256

The skeleton has the root workspace: `Cargo.toml`, `Cargo.lock`,
`rust-toolchain.toml`, `.cargo/config.toml` when it is there, and each member.
`--extra` adds a crate outside the workspace (a provider and its certify
harness), with its own lock file.

A target is the library (`src/lib.rs`), a binary (`src/main.rs`,
`src/bin/*.rs`, `src/bin/*/main.rs`), the build script, and each `[[bin]]`,
`[[test]]`, `[[bench]]` and `[[example]]` with a `path`. Test, bench and
example files that cargo finds by itself are not in the skeleton: a new test
file must not change the tag. The builds of the images do not name them.

Only the standard library (Python 3.11 or later, for `tomllib`).
"""

import glob
import hashlib
import sys
import tomllib
from pathlib import Path

STUB_MAIN = "fn main() {}\n"
STUB_LIB = ""


def member_dirs(root: Path) -> list[Path]:
    workspace = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]
    dirs = []
    for pattern in workspace.get("members", []):
        for match in sorted(glob.glob(str(root / pattern))):
            if (Path(match) / "Cargo.toml").is_file():
                dirs.append(Path(match))
    return dirs


def crate_files(crate: Path) -> dict[str, str]:
    """Relative path -> content, for one crate."""
    manifest_text = (crate / "Cargo.toml").read_text()
    manifest = tomllib.loads(manifest_text)
    files = {"Cargo.toml": manifest_text}
    if (crate / "Cargo.lock").is_file():
        files["Cargo.lock"] = (crate / "Cargo.lock").read_text()

    lib = manifest.get("lib", {})
    lib_path = lib.get("path", "src/lib.rs")
    if (crate / lib_path).is_file():
        files[lib_path] = STUB_LIB

    package = manifest.get("package", {})
    build = package.get("build", "build.rs")
    if isinstance(build, str) and (crate / build).is_file():
        files[build] = STUB_MAIN

    if package.get("autobins", True):
        if (crate / "src/main.rs").is_file():
            files["src/main.rs"] = STUB_MAIN
        for found in sorted(glob.glob(str(crate / "src/bin/*.rs"))):
            files[str(Path(found).relative_to(crate))] = STUB_MAIN
        for found in sorted(glob.glob(str(crate / "src/bin/*/main.rs"))):
            files[str(Path(found).relative_to(crate))] = STUB_MAIN

    for kind in ("bin", "test", "bench", "example"):
        for target in manifest.get(kind, []):
            path = target.get("path")
            if path:
                files[path] = STUB_MAIN
    return files


def skeleton(root: Path, extras: list[str]) -> dict[str, str]:
    files = {}
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"):
        if (root / name).is_file():
            files[name] = (root / name).read_text()
    crates = member_dirs(root) + [root / extra for extra in extras]
    for crate in crates:
        if not (crate / "Cargo.toml").is_file():
            sys.exit(f"skeleton.py: no Cargo.toml in {crate}")
        rel = crate.relative_to(root)
        for path, content in crate_files(crate).items():
            files[str(rel / path)] = content
    return files


def digest(files: dict[str, str]) -> str:
    total = hashlib.sha256()
    for path in sorted(files):
        total.update(path.encode())
        total.update(b"\0")
        total.update(hashlib.sha256(files[path].encode()).digest())
    return total.hexdigest()


def main() -> None:
    args = sys.argv[1:]
    extras = []
    while "--extra" in args:
        at = args.index("--extra")
        extras.append(args[at + 1])
        del args[at : at + 2]
    if len(args) != 2:
        sys.exit(__doc__)
    root = Path(args[0]).resolve()
    files = skeleton(root, extras)
    if args[1] == "--hash":
        print(digest(files))
        return
    out = Path(args[1])
    for path, content in files.items():
        target = out / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content)
    print(f"skeleton: {len(files)} files in {out} ({digest(files)})", file=sys.stderr)


if __name__ == "__main__":
    main()
