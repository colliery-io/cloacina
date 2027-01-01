"""Build and test the provider crate that a reader copies from the author guide.

The page `how-to/constructors/author-a-provider.md` shows the files of a
provider crate: each code block with a `title` is a file. This module writes
the files, and runs the tests of the page against the crates of this checkout:
the plain functions, then a member in the WASM sandbox (CLOACINA-T-1610).

Stdlib only.
"""

import os
import re
import subprocess
from pathlib import Path

PAGE = Path("docs/src/content/docs/how-to/constructors/author-a-provider.md")
OUT_DIR = Path("target/provider-guide")

# The folders of the page where a reader runs `cargo test`.
CRATES = (".", "sandbox-test")

# The crates of this checkout that a manifest of a page can name (this page,
# and the pages of `PROJECT_PAGES` in `tutorial_pages.py`).
LOCAL_CRATES = (
    "cloacina",
    "cloacina-constructor-contract",
    "cloacina-macros",
    "cloacina-testing",
    "cloacina-workflow",
    "cloacina-workflow-plugin",
)

_TITLED_BLOCK = re.compile(r'^```\w+ title="([^"]+)"\n(.*?)^```', re.MULTILINE | re.DOTALL)
_FROM_REGISTRY = re.compile(r'name = "(cloacina[\w-]*)"\nversion = "[^"]*"\nsource = "registry')


def files_of(text):
    """The files that a page shows, by path. Blocks with one title are one file, in page order."""
    files = {}
    for title, block in _TITLED_BLOCK.findall(text):
        files[title] = f"{files[title]}\n{block}" if title in files else block
    return files


def fidius_patch(root):
    """The lines of the fidius patch in the `Cargo.toml` of the checkout at `root`.

    TEMPORARY (CLOACINA-T-1780): remove it with that patch.
    """
    table = (root / "Cargo.toml").read_text(encoding="utf-8").partition("\n[patch.crates-io]\n")[2]
    return table.partition("\n[")[0]


def with_local_crates(manifest, root):
    """A manifest of the page, built against the crates of the checkout at `root`."""
    # All of them: the page's crates can also depend on one through the provider (CLOACINA-T-1608).
    patches = "".join(f'{name} = {{ path = "{(root / "crates" / name).as_posix()}" }}\n' for name in LOCAL_CRATES)
    # The checkout is a workspace: an empty table keeps the crate out of it.
    return f"{manifest}\n[workspace]\n\n[patch.crates-io]\n{patches}{fidius_patch(root)}"


def crates_from_registry(lock):
    """The cloacina crates that a `Cargo.lock` takes from crates.io, not from this checkout."""
    return _FROM_REGISTRY.findall(lock)


def check(project_root):
    """Write the crates of the page and run their tests. Returns 0 when they pass."""
    root = Path(project_root).resolve()
    out = root / OUT_DIR
    for name, text in files_of((root / PAGE).read_text(encoding="utf-8")).items():
        path = out / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.name == "Cargo.toml":
            text = with_local_crates(text, root)
            path.with_name("Cargo.lock").unlink(missing_ok=True)
        path.write_text(text, encoding="utf-8")
    env = os.environ.copy()
    env.setdefault("CARGO_TARGET_DIR", str(out / "target"))
    for name in CRATES:
        crate = out / name
        print(f"\n=== cargo test in {crate.relative_to(root)} ===", flush=True)
        code = subprocess.run(["cargo", "test"], cwd=crate, env=env, check=False).returncode
        if code != 0:
            print(f"FAILED: the crate of {PAGE} does not pass its tests", flush=True)
            return code
        released = crates_from_registry((crate / "Cargo.lock").read_text(encoding="utf-8"))
        if released:
            print(f"FAILED: {PAGE} names an old version of {released}: the tests ran on crates.io", flush=True)
            return 1
    return 0
