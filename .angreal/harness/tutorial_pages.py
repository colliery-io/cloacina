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

`check_python_page` does the same for the Python code of the embed tutorial
pages (CLOACINA-T-1620): one program from the Python blocks of a page, run with
the cloaca wheel of this checkout. `angreal demos tutorials python pages` runs
it, and `angreal demos tutorials python all` includes it.

Stdlib only.
"""

import os
import re
import shutil
import subprocess
from pathlib import Path

from .provider_guide import crates_from_registry, fidius_patch, files_of, with_local_crates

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
    "10-computation-graph": ["Mid: 100.53, Spread: 5.0 bps"],
}

# Pages whose Python blocks are excerpts, with the file that the Python lane
# runs for them. A page that is not here is run.
PYTHON_EXCERPT_PAGES = {
    "06-multi-tenancy": "examples/tutorials/python/workflows/06_multi_tenancy.py",
    "11-accumulators": "examples/tutorials/python/computation-graphs/11_accumulators.py",
}

# The lines for a page that defines workflows and says "run it as in tutorial
# 01": the program of tutorial 01, with the workflows of the page.
_RUN_AS_IN_01 = """
runner = cloaca.DefaultRunner("sqlite://app.db")
for name in {workflows}:
    result = runner.execute(name, cloaca.Context())
    print(name, result.status, result.final_context)
runner.shutdown()
"""
PYTHON_ENDINGS = {
    "02-context": _RUN_AS_IN_01.format(workflows=["pass_data", "diamond"]),
    "08-task-deferral": _RUN_AS_IN_01.format(workflows=["deferred_pipeline"]),
}

# What the output of the Python program of a page must have.
PYTHON_OUTPUT = {
    "01-first-workflow": ["status: Completed", "Hello World!"],
    "02-context": ["pass_data Completed", "diamond Completed"],
    "04-error-handling": RUN_PAGES["04-error-handling"],
    "05-cron-scheduling": ["Daily report generated at"],
    "07-event-triggers": ["Validated: data_5.csv"],
    "08-task-deferral": ["deferred_pipeline Completed"],
    "10-computation-graph": RUN_PAGES["10-computation-graph"],
    "14-packaged-triggers": ["Validating: orders_20260328.parquet", "Completed"],
}

# The programs of pages 05 and 07 wait 65 and 30 seconds for a schedule.
PYTHON_TIMEOUT_S = 180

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

_PYTHON_BLOCK = re.compile(r"^```python[^\n]*\n(.*?)^```", re.MULTILINE | re.DOTALL)
# The result that a page gives in a comment after `result = ...`.
_PROMISED_RESULT = re.compile(r"^# → (.+)$", re.MULTILINE)
_RUST_BLOCK = re.compile(r"^```rust[^\n]*\n(.*?)^```", re.MULTILINE | re.DOTALL)
_CODE_BLOCK = re.compile(r"^```(\w*)([^\n]*)\n(.*?)^```", re.MULTILINE | re.DOTALL)
# The one form of a title that `files_of` reads.
_TITLE = re.compile(r' title="([^"]+)"')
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
        f"publish = false\n\n[workspace]\n\n[dependencies]\n{local}{OTHER_DEPENDENCIES}"
        f"\n[patch.crates-io]\n{fidius_patch(root)}",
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


def python_pages(project_root):
    """`(name, path)` of each embed tutorial page that has Python code to run."""
    return [
        (path.stem, path)
        for path in sorted((Path(project_root) / PAGES_DIR).iterdir())
        if path.suffix in (".md", ".mdx")
        and path.stem not in PYTHON_EXCERPT_PAGES
        and _PYTHON_BLOCK.search(path.read_text(encoding="utf-8"))
    ]


def python_project_of(name, text):
    """`(files, commands)` of the Python code of a page.

    The Python blocks make one program, in page order, as a reader copies
    them. A result that the page gives in a comment becomes an assertion. A
    page whose Python blocks have titles shows a project: its files and its
    commands are the titled blocks (see `PROJECT_PAGES`).
    """
    titles = [t for language, t, _ in _CODE_BLOCK.findall(text) if language == "python"]
    if any(titles):
        if not all(titles):
            raise ValueError("a Python block has no title, and other Python blocks have one")
        projects = projects_of(text, untitled=("", "toml", "bash"))
        if len(projects) != 1:
            raise ValueError(f"not one project: {sorted(projects)}")
        return next(iter(projects.values()))
    program = "\n".join(_PYTHON_BLOCK.findall(text)) + PYTHON_ENDINGS.get(name, "")
    program = _PROMISED_RESULT.sub(r"assert result == \1, result", program)
    return {"program.py": program}, ["python program.py"]


def check_python_page(project_root, name, path, python_exe):
    """Run the Python code of one tutorial page with `python_exe`, the Python
    that has the cloaca wheel, and look for the text of `PYTHON_OUTPUT`.

    Returns 0 when the page passes.
    """
    root = Path(project_root).resolve()
    page = path.relative_to(root)
    try:
        files, commands = python_project_of(name, path.read_text(encoding="utf-8"))
    except ValueError as e:
        print(f"FAILED: {page}: {e}", flush=True)
        return 1
    folder = root / OUT_DIR / "python" / name
    shutil.rmtree(folder, ignore_errors=True)
    write_files(folder, files)
    env = {**os.environ, "PYTHONUNBUFFERED": "1"}
    env["PATH"] = os.pathsep.join([str(Path(python_exe).parent), env["PATH"]])
    try:
        ran = subprocess.run(
            ["bash", "-e", "-c", "\n".join(commands)],
            cwd=folder,
            env=env,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=PYTHON_TIMEOUT_S,
        )
    except subprocess.TimeoutExpired as e:
        output = e.stdout or b""
        print(output.decode("utf-8", "replace") if isinstance(output, bytes) else output, flush=True)
        print(f"FAILED: the Python code of {page} did not end in {PYTHON_TIMEOUT_S} s", flush=True)
        return 1
    print(ran.stdout, flush=True)
    if ran.returncode != 0:
        print(f"FAILED: the Python code of {page} exited {ran.returncode}", flush=True)
        return 1
    missing = [text for text in PYTHON_OUTPUT.get(name, []) if text not in ran.stdout]
    if missing:
        print(f"FAILED: the Python output of {page} does not have: {missing}", flush=True)
        return 1
    return 0


def write_files(folder, files):
    """Write `{path: text}` under `folder`."""
    for file, text in files.items():
        target = folder / file
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")


def projects_of(text, untitled=()):
    """`{project: (files, commands)}` from the code blocks of a page.

    Raises `ValueError` for a block with no title, and for a project with no
    files or no commands: the check would not run that code. A block with no
    title in a language of `untitled` is left out.
    """
    commands = {}
    for language, attributes, code in _CODE_BLOCK.findall(text):
        title = _TITLE.fullmatch(attributes)
        if title is None and language in untitled:
            continue
        if title is None:
            raise ValueError(f"a {language or 'code'} block has no title: {code.splitlines()[:1]}")
        if language == "bash":
            commands.setdefault(title.group(1), []).extend(code.splitlines())
    files = {}
    for title, code in files_of(text).items():
        if title not in commands:
            name, _, file = title.partition("/")
            files.setdefault(name, {})[file] = code
    if files.keys() != commands.keys():
        raise ValueError(f"no files or no bash block: {sorted(files.keys() ^ commands.keys())}")
    return {name: (files[name], commands[name]) for name in files}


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

    for project_name, (files, commands) in projects.items():
        if ("Cargo.toml" in files) != (python_exe is None):
            continue
        folder = root / OUT_DIR / name / project_name
        shutil.rmtree(folder, ignore_errors=True)
        write_files(folder, {
            file: with_local_crates(code, root) if file == "Cargo.toml" else code
            for file, code in files.items()
        })
        for command in commands:
            print(f"[{project_name}] $ {command}", flush=True)
            ran = subprocess.run(["bash", "-c", command], cwd=folder, env=env, check=False)
            if ran.returncode != 0:
                print(f"FAILED: `{command}` of the project {project_name!r} of {page}", flush=True)
                return ran.returncode
        if python_exe is None:
            released = crates_from_registry((folder / "Cargo.lock").read_text(encoding="utf-8"))
            if released:
                print(f"FAILED: {page} names an old version of {released}: the tests ran on crates.io", flush=True)
                return 1
    return 0


def bash_commands(page: Path) -> str:
    """The text of the bash blocks of a page, each command on one line."""
    blocks = re.findall(r"```bash\n(.*?)```", page.read_text(), flags=re.DOTALL)
    text = "\n".join(blocks).replace("\\\n", " ")
    return "\n".join(" ".join(line.split()) for line in text.splitlines())
