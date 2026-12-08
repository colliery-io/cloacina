"""Read facts from a Cargo manifest without a TOML library.

Standard library only, so that the angreal tasks and their tests can use it
with any Python 3.9 or later.
"""

from pathlib import Path


TEMPLATE_PLACEHOLDER = "__WORKSPACE__"


def is_template_manifest(project_path: Path) -> bool:
    """True when the project's `Cargo.toml` holds the `__WORKSPACE__`
    placeholder.

    Such a project is a template: a test writes the real workspace path into
    a copy before it builds. Cargo cannot load the template itself.
    """
    try:
        text = (project_path / "Cargo.toml").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    return TEMPLATE_PLACEHOLDER in text


def is_standalone_workspace(project_path: Path, repo_root: Path) -> bool:
    """True when the project at `project_path` declares its own `[workspace]`.

    Such a project builds into its own `target/`, so a task can delete that
    folder after the build. The repo root and a workspace member build into
    the shared `target/` at the repo root: this returns False for them.

    The `[workspace]` header can come after `[package]` (every example puts
    `[package]` first), so the whole manifest is read. `[workspace.*]`
    sub-tables alone do not count.
    """
    try:
        if project_path.resolve() == repo_root.resolve():
            return False
    except OSError:
        return False
    manifest = project_path / "Cargo.toml"
    try:
        text = manifest.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if line == "[workspace]":
            return True
    return False
