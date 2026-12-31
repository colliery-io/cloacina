"""Staged copies of the example packages.

A fixture of this repository can name the cloacina crates by a path that
starts with `__WORKSPACE__`. Cargo cannot load it as it is: a lane makes a
copy, and writes the path of the workspace in it. That is this checkout for a
compiler on this machine, and `COMPILER_IMAGE_WORKSPACE` for the compiler
image.
"""

from __future__ import annotations

import re
import shutil
import tempfile
from collections.abc import Iterable
from pathlib import Path

from .paths import FIXTURES, REPO_ROOT

WORKSPACE_MARK = "__WORKSPACE__"
# The workspace that the compiler image carries.
COMPILER_IMAGE_WORKSPACE = "/workspace"

# The files of a Rust fixture that its package needs.
RUST_FIXTURE_FILES = ("package.toml", "Cargo.toml", "src/lib.rs")

# A path dependency on a workspace crate:
# `{ path = "__WORKSPACE__/crates/…" [, features = […]] }`.
_PATH_DEPENDENCY = re.compile(
    r'\{\s*path\s*=\s*"__WORKSPACE__/crates/[^"]+"'
    r"(?:\s*,\s*(?P<features>features\s*=\s*\[[^\]]*\]))?\s*\}"
)
# `0.10` is the version that the fixtures name. The compiler's
# `--dev-workspace` gives the crates, so crates.io need not have it.
_VERSION_DEPENDENCY = "0.10"


def with_version_dependencies(manifest: str) -> str:
    """The text of a `Cargo.toml` with each workspace path dependency as a
    crates.io version dependency.

    That is the form that `cloacinactl package new` writes. It resolves only
    in a compiler that runs with `--dev-workspace`, which patches the version
    dependencies to the local crates.
    """

    def version(match: re.Match) -> str:
        features = match.group("features")
        if features:
            return f'{{ version = "{_VERSION_DEPENDENCY}", {features} }}'
        return f'"{_VERSION_DEPENDENCY}"'

    return _PATH_DEPENDENCY.sub(version, manifest)


def replace_in_files(files: Iterable[Path], replacements: dict[str, str]) -> None:
    """Replace each text in each file. A file with none of them is not written."""
    for path in files:
        text = path.read_text()
        changed = text
        for old, new in replacements.items():
            changed = changed.replace(old, new)
        if changed != text:
            path.write_text(changed)


def write_workspace(files: Iterable[Path], workspace: Path | str = REPO_ROOT) -> None:
    """Write the path of the workspace in the files, in place of `__WORKSPACE__`."""
    replace_in_files(files, {WORKSPACE_MARK: str(workspace)})


def _staging_folder(path: Path) -> Path:
    """`path`, when it is in `target/` of this checkout or in the folder for
    temporary files. Files are removed in a staging folder only."""
    real = path.resolve()
    for parent in (REPO_ROOT / "target", Path(tempfile.gettempdir())):
        if parent.resolve() in real.parents:
            return path
    raise ValueError(f"{path} is not a staging folder: it is not in target/ or in the temporary folder")


def _remove_what_the_source_lost(src: Path, dst: Path, ignored) -> None:
    """Remove each file and folder of `dst` that `src` does not have, or has
    as the other kind. The names that `ignored` gives stay."""
    names = sorted(path.name for path in dst.iterdir())
    for name in set(names) - set(ignored(str(dst), names)):
        ours, theirs = dst / name, src / name
        is_folder = ours.is_dir() and not ours.is_symlink()
        if is_folder and theirs.is_dir():
            _remove_what_the_source_lost(theirs, ours, ignored)
        elif is_folder:
            shutil.rmtree(ours)
        elif not theirs.is_file():
            ours.unlink()


def copy_package(
    src: Path,
    dst: Path,
    workspace: Path | str = REPO_ROOT,
    ignore: Iterable[str] = ("target", "__pycache__"),
) -> Path:
    """Copy the folder of a package, and write the path of the workspace in
    its `package.toml` and `Cargo.toml`. A copy that is there already loses
    the files that the package does not have, but it keeps the names of
    `ignore`, such as its `target/`."""
    ignored = shutil.ignore_patterns(*ignore)
    if dst.exists():
        _remove_what_the_source_lost(src, _staging_folder(dst), ignored)
    shutil.copytree(src, dst, dirs_exist_ok=True, ignore=ignored)
    write_workspace((path for name in ("package.toml", "Cargo.toml") if (path := dst / name).exists()), workspace)
    return dst


def stage_fixture(
    home: Path,
    fixture: str,
    *,
    workspace: Path | str = REPO_ROOT,
    rename_to: str | None = None,
    version: str | None = None,
    suffix: str = "",
    version_dependencies: bool = False,
) -> Path:
    """Copy a Rust fixture of `examples/fixtures/` to
    `<home>/staged-<name><suffix>`, and write the path of the workspace in it.

    `rename_to` gives the package a new name, so its content hash is new too.
    `version` takes the place of version 0.1.0. `suffix` lets two copies with
    one name be in one home. `version_dependencies`: see
    `with_version_dependencies`.
    """
    src = FIXTURES / fixture
    dst = home / f"staged-{rename_to or fixture}{suffix}"
    if dst.exists():
        shutil.rmtree(dst)
    (dst / "src").mkdir(parents=True)
    for rel in RUST_FIXTURE_FILES:
        text = (src / rel).read_text()
        if version_dependencies and rel == "Cargo.toml":
            text = with_version_dependencies(text)
        # The comments of a fixture name the mark too, and `cloacinactl
        # package pack` refuses it anywhere in a manifest.
        text = text.replace(WORKSPACE_MARK, str(workspace))
        if rename_to is not None:
            text = text.replace(fixture, rename_to)
            text = text.replace(fixture.replace("-", "_"), rename_to.replace("-", "_"))
        if version is not None and rel in ("package.toml", "Cargo.toml"):
            text = text.replace('version = "0.1.0"', f'version = "{version}"')
        (dst / rel).write_text(text)
    return dst
