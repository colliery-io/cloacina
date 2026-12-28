"""Build the Rust code that a reader copies from the embed tutorial pages.

The example crates in `examples/tutorials/` are not the code on the pages, so
a page can show code that does not compile while the example crates pass
(CLOACINA-T-1603). This module makes one crate from the Rust code blocks of
each page, in page order, as a reader does, and builds it against the crates
of this checkout. `angreal demos tutorials rust pages` runs it, and
`angreal demos tutorials rust all` includes it.

A page in `BUILD_SCRIPT_PAGES` shows a `build.rs`. For it, the module makes a
crate with that file as its build script (CLOACINA-T-1621).

A page in `PROJECT_PAGES` shows whole projects, and gives each code block a
title. The module writes the files of each project and runs the commands of
the page in it (CLOACINA-T-1606). The Rust lane takes the projects with a
`Cargo.toml`, the Python lane takes the others.

Stdlib only.
"""

import os
import re
import shutil
import subprocess
from pathlib import Path

PAGES_DIR = Path("docs/src/content/docs/tutorials/embed")
OUT_DIR = Path("target/tutorial-pages")

# Pages whose Rust blocks are excerpts of an example crate (statements with
# no function around them), with the crate that CI runs for them. A page that
# is not here is built, so a new page is checked from its first commit.
EXCERPT_PAGES = {
    "06-multi-tenancy": "examples/tutorials/workflows/library/06-multi-tenancy",
    "09-workflow-registry": "examples/features/workflows/registry-execution",
    "11-accumulators": "examples/tutorials/computation-graphs/library/11-accumulators",
    "13-routing": "examples/tutorials/computation-graphs/library/13-routing",
}

# Pages whose program ends by itself in a short time: the harness runs it and
# looks for each text in the output. The other programs wait on a schedule
# for minutes, so the harness only builds them.
RUN_PAGES = {
    "01-first-workflow": ["status: Completed", "Hello World!"],
    "04-error-handling": [
        "Scheduled retry for task",
        "(attempt 3)",
        "flaky succeeded on attempt 3",
        "status: Completed",
    ],
}

# Pages that show the `build.rs` of a crate, with the path of each page. The
# harness builds a crate that has the `build.rs` block of the page as its
# build script, against `cloacina-build` of this checkout.
BUILD_SCRIPT_PAGES = {
    "cloacina-build": Path("docs/src/content/docs/reference/cloacina-build.md"),
}

# Pages that show whole projects. The title of a code block is
# `<project>/<file>`; blocks with one title make one file, in page order. The
# title of a `bash` block is the project whose folder its commands run in.
# Each code block of such a page needs a title, so that none stays unchecked.
PROJECT_PAGES = {
    "testing-workflows": Path("docs/src/content/docs/how-to/embed/testing-workflows.md"),
}

# The crates of this checkout that a page can name.
LOCAL_CRATES = [
    "cloacina",
    "cloacina-workflow",
    "cloacina-computation-graph",
    "cloacina-macros",
]

# Each third-party crate that a page tells the reader to add.
OTHER_DEPENDENCIES = """\
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
chrono = "0.4"
tracing = "0.1"
tracing-subscriber = "0.3"
"""

_RUST_BLOCK = re.compile(r"^```rust[^\n]*\n(.*?)^```", re.MULTILINE | re.DOTALL)
_CODE_BLOCK = re.compile(r"^```(\w*)([^\n]*)\n(.*?)^```", re.MULTILINE | re.DOTALL)
_TITLE = re.compile(r'title="([^"]+)"')
# A dependency on a crate of this repository in the `Cargo.toml` of a page.
_CLOACINA_PIN = re.compile(r"^(cloacina[\w-]*) = (.+)$", re.MULTILINE)
_BUILD_SCRIPT_BLOCK = re.compile(
    r'^```rust title="build\.rs"\n(.*?)^```', re.MULTILINE | re.DOTALL
)


def rust_blocks(text):
    """The Rust code blocks of a page, in page order."""
    return [m.group(1) for m in _RUST_BLOCK.finditer(text)]


def program_of(text):
    """One `main.rs` from the Rust blocks of a page, or `None` with no block.

    A page that defines only items gets an empty `main`.
    """
    blocks = rust_blocks(text)
    if not blocks:
        return None
    source = "\n".join(blocks)
    if not re.search(r"^\s*(async\s+)?fn\s+main\s*\(", source, re.MULTILINE):
        source += "\nfn main() {}\n"
    return source


def build_script_of(text):
    """The `build.rs` block of a page, or `None` when the page does not have one block of it."""
    blocks = _BUILD_SCRIPT_BLOCK.findall(text)
    return blocks[0] if len(blocks) == 1 else None


def pages(project_root):
    """`(name, path)` of each page that has Rust code to build: the embed
    tutorial pages, then the pages of `BUILD_SCRIPT_PAGES` and `PROJECT_PAGES`."""
    found = []
    for path in sorted((Path(project_root) / PAGES_DIR).iterdir()):
        if path.suffix not in (".md", ".mdx") or path.stem in EXCERPT_PAGES:
            continue
        if rust_blocks(path.read_text(encoding="utf-8")):
            found.append((path.stem, path))
    found.extend((name, Path(project_root) / rel) for name, rel in {**BUILD_SCRIPT_PAGES, **PROJECT_PAGES}.items())
    return found


def write_crate(project_root, name, source):
    """Write the crate of one page under `target/tutorial-pages/`. Returns its folder."""
    root = Path(project_root).resolve()
    crate = root / OUT_DIR / name
    (crate / "src").mkdir(parents=True, exist_ok=True)
    local = "".join(
        f'{c} = {{ path = "{(root / "crates" / c).as_posix()}" }}\n' for c in LOCAL_CRATES
    )
    (crate / "Cargo.toml").write_text(
        f'[package]\nname = "page-{name}"\nversion = "0.0.0"\nedition = "2024"\n'
        f"publish = false\n\n[workspace]\n\n[dependencies]\n{local}{OTHER_DEPENDENCIES}",
        encoding="utf-8",
    )
    (crate / "src" / "main.rs").write_text(source, encoding="utf-8")
    return crate


def write_build_script_crate(project_root, name, script):
    """Write a binary crate with `script` as its `build.rs`. Returns its folder."""
    root = Path(project_root).resolve()
    crate = root / OUT_DIR / name
    (crate / "src").mkdir(parents=True, exist_ok=True)
    helper = (root / "crates" / "cloacina-build").as_posix()
    (crate / "Cargo.toml").write_text(
        f'[package]\nname = "page-{name}"\nversion = "0.0.0"\nedition = "2024"\n'
        f"publish = false\n\n[workspace]\n\n[build-dependencies]\n"
        f'cloacina-build = {{ path = "{helper}" }}\n',
        encoding="utf-8",
    )
    (crate / "build.rs").write_text(script, encoding="utf-8")
    (crate / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
    return crate


def check_page(project_root, name, path):
    """Build the program of one page, and run it when `RUN_PAGES` names it.

    Returns 0 when the page passes.
    """
    if name in PROJECT_PAGES:
        return check_projects(project_root, name, path)
    root = Path(project_root).resolve()
    text = path.read_text(encoding="utf-8")
    if name in BUILD_SCRIPT_PAGES:
        script = build_script_of(text)
        if script is None:
            print(
                f'FAILED: {path.relative_to(root)} does not have one ```rust title="build.rs" block',
                flush=True,
            )
            return 1
        crate = write_build_script_crate(root, name, script)
    else:
        crate = write_crate(root, name, program_of(text))
    env = os.environ.copy()
    # One build folder for all pages: they have the same dependencies.
    env.setdefault("CARGO_TARGET_DIR", str(root / OUT_DIR / "target"))

    built = subprocess.run(["cargo", "build"], cwd=crate, env=env, check=False)
    if built.returncode != 0:
        print(f"FAILED: the Rust code of {path.relative_to(root)} does not build", flush=True)
        return built.returncode
    expected = RUN_PAGES.get(name)
    if expected is None:
        return 0

    # The program makes its SQLite file in the current folder.
    for stale in crate.glob("*.db*"):
        stale.unlink()
    ran = subprocess.run(
        ["cargo", "run", "--quiet"],
        cwd=crate,
        env=env,
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    print(ran.stdout, flush=True)
    if ran.returncode != 0:
        print(f"FAILED: the program of {path.relative_to(root)} exited {ran.returncode}", flush=True)
        return ran.returncode
    missing = [text for text in expected if text not in ran.stdout]
    if missing:
        print(
            f"FAILED: the output of {path.relative_to(root)} does not have: {missing}",
            flush=True,
        )
        return 1
    return 0


class Project:
    """One project that a page shows: its files, and its commands in page order."""

    def __init__(self):
        self.files = {}
        self.commands = []

    def is_rust(self):
        return "Cargo.toml" in self.files


def projects_of(text):
    """`{name: Project}` from the code blocks of a page.

    Raises `ValueError` for a block with no title, and for a project with no
    files or no commands: the check would not run that code.
    """
    projects = {}
    for language, attributes, code in _CODE_BLOCK.findall(text):
        title = _TITLE.search(attributes)
        if title is None:
            raise ValueError(f"a {language or 'code'} block has no title: {code.splitlines()[:1]}")
        name, _, file = title.group(1).partition("/")
        project = projects.setdefault(name, Project())
        if language == "bash":
            project.commands.extend(code.splitlines())
        elif file:
            project.files[file] = "\n".join(filter(None, [project.files.get(file), code]))
        else:
            raise ValueError(f"the title {name!r} names no file")
    for name, project in projects.items():
        if not project.files or not project.commands:
            raise ValueError(f"the project {name!r} needs files and a bash block")
    return projects


def local_manifest(root, manifest):
    """`manifest` with each cloacina crate taken from the checkout `root`, as
    a workspace of its own."""

    def use_path(pin):
        name, spec = pin.groups()
        local = f'path = "{(root / "crates" / name).as_posix()}"'
        if spec.startswith('"'):
            return f"{name} = {{ {local} }}"
        return f"{name} = " + re.sub(r'version = "[^"]*"', local, spec)

    return _CLOACINA_PIN.sub(use_path, manifest) + "\n[workspace]\n"


def check_projects(project_root, name, path, python_exe=None):
    """Run the commands of the Rust projects of a page, or of its Python
    projects when `python_exe` names the Python that has the cloaca wheel.

    Returns 0 when each command passes.
    """
    root = Path(project_root).resolve()
    page = path.relative_to(root)
    try:
        projects = projects_of(path.read_text(encoding="utf-8"))
    except ValueError as e:
        print(f"FAILED: {page}: {e}", flush=True)
        return 1
    env = os.environ.copy()
    if python_exe is None:
        env.setdefault("CARGO_TARGET_DIR", str(root / OUT_DIR / "target"))
    else:
        env["PATH"] = os.pathsep.join([str(Path(python_exe).parent), env["PATH"]])

    for project_name, project in projects.items():
        if project.is_rust() != (python_exe is None):
            continue
        folder = root / OUT_DIR / name / project_name
        shutil.rmtree(folder, ignore_errors=True)
        for file, code in project.files.items():
            target = folder / file
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(local_manifest(root, code) if file == "Cargo.toml" else code, encoding="utf-8")
        for command in project.commands:
            print(f"[{project_name}] $ {command}", flush=True)
            ran = subprocess.run(["bash", "-c", command], cwd=folder, env=env, check=False)
            if ran.returncode != 0:
                print(f"FAILED: `{command}` of the project {project_name!r} of {page}", flush=True)
                return ran.returncode
    return 0


def bash_commands(page: Path) -> str:
    """The text of the bash blocks of a page, each command on one line."""
    blocks = re.findall(r"```bash\n(.*?)```", page.read_text(), flags=re.DOTALL)
    text = "\n".join(blocks).replace("\\\n", " ")
    return "\n".join(" ".join(line.split()) for line in text.splitlines())
