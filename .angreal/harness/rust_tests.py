"""Which command runs each Rust test program of the workspace.

A test program is a file `crates/<crate>/tests/<name>.rs`, or a folder
`crates/<crate>/tests/<name>/` with a `main.rs`. A lane or a CI step names the
programs that it runs, so a new program can be run by nothing (CLOACINA-T-1694).
`programs_that_nothing_runs` finds such a program.

It reads the source only, with the standard library: no cargo.
"""

from __future__ import annotations

import ast
import re
from collections.abc import Iterator
from dataclasses import dataclass
from fnmatch import fnmatchcase
from pathlib import Path

from .cargo import core_test_commands

# With one of these and no `--test`, cargo runs no program of `tests/`.
_OTHER_TARGETS = {"--lib", "--doc", "--bins", "--bin", "--examples", "--example", "--benches", "--bench"}


@dataclass(frozen=True)
class CargoTest:
    """What one `cargo test` command runs."""

    crates: tuple[str, ...]
    # Patterns of `--test`; `*` for a command that runs each program.
    programs: tuple[str, ...]

    def runs(self, crate: str, program: str) -> bool:
        """True when the command runs the program of the crate."""
        return crate in self.crates and any(fnmatchcase(program, pattern) for pattern in self.programs)


def parse(words: list[str]) -> CargoTest:
    """The command `words`, from `cargo test` on."""
    if "--" in words:
        words = words[: words.index("--")]

    def values(*flags: str) -> tuple[str, ...]:
        return tuple(value for flag, value in zip(words, words[1:]) if flag in flags)

    programs = values("--test")
    if "--tests" in words or "--all-targets" in words or not (programs or _OTHER_TARGETS & set(words)):
        programs = ("*",)
    return CargoTest(values("-p", "--package"), programs)


def of_workflow(text: str) -> Iterator[CargoTest]:
    """The commands of a workflow file."""
    text = text.replace("\\\n", " ")
    for line in re.findall(r"^(?!\s*#).*?\b(cargo test\b[^\n;|&]*)", text, re.MULTILINE):
        yield parse([word.strip("\"'") for word in line.split()])
    # The job "Crate Tests" has one command in a loop: the crates are the list
    # of the step "Crates whose tests run", and a `case` gives the targets.
    crates = re.search(r"^ *crates=\$\(jq -cn '\$ARGS\.positional' --args ([a-z\s-]+)\)", text, re.MULTILINE)
    if crates:
        targets = dict(re.findall(r"^ *([\w*-]+)\) targets=\(([^)]*)\)", text, re.MULTILINE))
        for crate in crates.group(1).split():
            yield parse(["cargo", "test", "-p", crate, *targets.get(crate, targets["*"]).split()])


def of_task_file(text: str) -> Iterator[CargoTest]:
    """The commands of a task file: each list that starts with `cargo`, `test`."""
    for node in ast.walk(ast.parse(text)):
        if isinstance(node, ast.List):
            words = [n.value if isinstance(n, ast.Constant) and isinstance(n.value, str) else "" for n in node.elts]
            if words[:2] == ["cargo", "test"]:
                yield parse(words)


def commands(root: Path) -> list[CargoTest]:
    """Each `cargo test` command of the workflows and of the tasks. A coverage
    run does not count: it leaves out the programs that need a feature."""
    found = [parse(words) for backend in ("postgres", "sqlite") for words in core_test_commands(backend, [])]
    for path in sorted((root / ".github" / "workflows").glob("*.yml")):
        found += of_workflow(path.read_text())
    for path in sorted((root / ".angreal").rglob("*.py")):
        # `harness/cargo.py` is above. The rest of the library has no lane.
        if path.relative_to(root / ".angreal").parts[0] != "harness":
            found += of_task_file(path.read_text())
    return found


def programs(root: Path) -> list[tuple[str, str]]:
    """Each test program of the workspace: its crate and its name. A file that
    a program of the crate takes in with `#[path]` runs in that program."""
    found = []
    for folder in sorted(root.glob("crates/*/tests")):
        crate = folder.parent.name
        taken_in = {
            name for path in folder.rglob("*.rs") for name in re.findall(r'#\[path = "\.\./(\w+)\.rs"\]', path.read_text())
        }
        found += [(crate, path.stem) for path in sorted(folder.glob("*.rs")) if path.stem not in taken_in]
        found += [(crate, path.parent.name) for path in sorted(folder.glob("*/main.rs"))]
    return found


def programs_that_nothing_runs(root: Path) -> list[str]:
    """The test programs that no task and no CI step runs."""
    found = commands(root)
    return [
        f"crates/{crate}/tests: no task and no CI step runs the test program `{program}`"
        for crate, program in programs(root)
        if not any(command.runs(crate, program) for command in found)
    ]
