"""Checks of the structure of `.angreal/`. CI runs them in "Quick Checks".

    /usr/bin/python3 -I .angreal/harness/structure.py

1. No module imports a module that registers a command. A lane that needs the
   code of a second lane takes it from `harness/`. `__init__.py`, the root task
   files, `ci/` and each `all.py` may: they register or call whole commands.
2. No BDD step file imports a second one: `test/bdd/step_helpers.py` has the
   shared helpers.
3. Only `harness/docker.py` can remove the volume of the dev Postgres, and only
   `services/` and `purge/` may ask for it.
4. A root `task_*.py` has imports only, and no two of them define one name.
5. A command that can remove a volume of a compose project, or make a shared
   container again, has a description for agents (`tool=`) with the risk level
   `destructive`.

It reads the source only: no angreal, no Docker.
"""

from __future__ import annotations

import ast
import re
import sys
from collections.abc import Iterator
from pathlib import Path

DEV_FILE = "docker-compose.yaml"
DEV_VOLUME = "cloacina_postgres_data"
# The words that stop or remove something in `docker compose`.
REMOVES = {"down", "rm", "-v", "--volumes"}
# The words that remove the volumes of a compose project, or a container that
# runs already.
REMOVES_STATE = {"-v", "--volumes", "--force-recreate"}
MAY_REMOVE = ("services/", "purge/", "harness/docker.py", "harness/tests/", "harness/structure.py")


class Module:
    """One Python file below `.angreal/`."""

    def __init__(self, root: Path, path: Path):
        self.path = path.relative_to(root).as_posix()
        self.tree = ast.parse(path.read_text(), str(path))
        parts = path.relative_to(root).with_suffix("").parts
        self.package = parts[:-1]
        self.name = ".".join(self.package if parts[-1] == "__init__" else parts)

    def imports(self) -> Iterator[tuple[int, str]]:
        """Each name that the file imports, with its line: the module, and the
        module with the imported name, which can be a module too."""
        for node in ast.walk(self.tree):
            if isinstance(node, ast.Import):
                yield from ((node.lineno, alias.name) for alias in node.names)
            elif isinstance(node, ast.ImportFrom):
                base = self.package[: len(self.package) - node.level + 1] if node.level else ()
                module = ".".join((*base, *([node.module] if node.module else [])))
                yield node.lineno, module
                yield from ((node.lineno, f"{module}.{alias.name}") for alias in node.names)

    def is_lane(self) -> bool:
        """Whether the file registers a command."""
        return any(
            isinstance(node, ast.Call) and ast.unparse(node.func) in ("angreal.command", "command")
            for node in ast.walk(self.tree)
        )


def modules(root: Path) -> list[Module]:
    """Each Python file of the harness. The behaviour suite is a program of its own."""
    return [
        Module(root, path)
        for path in sorted(root.rglob("*.py"))
        if not {"suite", "__pycache__"} & set(path.relative_to(root).parts)
    ]


def imports_of_lanes(found: list[Module]) -> list[str]:
    """Rule 1."""
    lanes = {module.name for module in found if module.is_lane()}
    errors = []
    for module in found:
        file = module.path.rsplit("/", 1)[-1]
        if file in ("__init__.py", "all.py") or module.path.startswith("ci/") or _is_root_task(module):
            continue
        for line, name in module.imports():
            if name in lanes and name != module.name:
                errors.append(f"{module.path}:{line}: imports the lane `{name}`; move the shared code to `harness/`")
    return errors


def imports_of_step_files(found: list[Module]) -> list[str]:
    """Rule 2."""
    step_files = {module.name for module in found if module.path.startswith("test/bdd/") and module.path.endswith("_steps.py")}
    return [
        f"{module.path}:{line}: imports the step file `{name}`; move the shared code to `step_helpers.py`"
        for module in found
        if module.name in step_files
        for line, name in module.imports()
        if name in step_files
    ]


def _words(node: ast.AST) -> set[str]:
    """The string constants below `node`."""
    return {n.value for n in ast.walk(node) if isinstance(n, ast.Constant) and isinstance(n.value, str)}


def _names(node: ast.AST) -> set[str]:
    """The names, the attributes and the imported names below `node`."""
    names = set()
    for n in ast.walk(node):
        if isinstance(n, ast.Name):
            names.add(n.id)
        elif isinstance(n, ast.Attribute):
            names.add(n.attr)
        elif isinstance(n, ast.alias):
            names.add(n.name)
    return names


def removals_of_the_dev_volume(found: list[Module]) -> list[str]:
    """Rule 3. A top-level statement (a function, most often) that names the
    dev compose file, or its helper, has no word that removes something."""
    errors = []
    for module in found:
        if module.path.startswith(MAY_REMOVE):
            continue
        for node in module.tree.body:
            words, names = _words(node), _names(node)
            where = f"{module.path}:{node.lineno}"
            if "remove_dev_services" in names:
                errors.append(f"{where}: removes the dev volume; only `angreal services` and `angreal purge` may")
            names_dev = names & {"DEV_COMPOSE_FILE", "dev_compose"} or any(
                word == DEV_FILE or word.endswith(f"/{DEV_FILE}") for word in words
            )
            if names_dev and words & REMOVES:
                errors.append(f"{where}: stops or removes the dev services; use a database of the run instead")
            for word in words:
                # Prose has a volume name or a shell line in it too. So only a
                # word on its own, or a command line, counts.
                if word == DEV_VOLUME or re.match(rf"docker\b.*{re.escape(DEV_FILE)}.*\bdown\b.*(-v|--volumes)\b", word):
                    errors.append(f"{where}: names the dev volume or a command that removes it")
    return errors


def _is_root_task(module: Module) -> bool:
    return "/" not in module.path and module.path.startswith("task_")


def _is_docstring(node: ast.AST) -> bool:
    return isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant)


def root_task_files(found: list[Module]) -> list[str]:
    """Rule 4. angreal loads the root task files into one namespace, so a name
    of one file replaces the same name of a second."""
    errors = []
    owners: dict[str, str] = {}
    for module in filter(_is_root_task, found):
        for node in module.tree.body:
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                names = [alias.asname or alias.name.split(".")[0] for alias in node.names]
            elif _is_docstring(node):
                continue
            else:
                errors.append(f"{module.path}:{node.lineno}: has code; a root task file has imports only")
                names = [node.name] if hasattr(node, "name") else [
                    n.id for n in ast.walk(node) if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Store)
                ]
            for name in names:
                owner = owners.setdefault(name, module.path)
                if owner != module.path:
                    errors.append(f"{module.path}:{node.lineno}: `{name}` is a name of {owner} too")
    return errors


def _command(function: ast.AST) -> ast.Call | None:
    """The `angreal.command(...)` decorator of a function, when it has one."""
    for decorator in getattr(function, "decorator_list", []):
        if isinstance(decorator, ast.Call) and ast.unparse(decorator.func) in ("angreal.command", "command"):
            return decorator
    return None


def _removes_shared_state(function: ast.FunctionDef) -> bool:
    """True when the function removes the volumes of a compose project, or
    makes a container again. It calls `remove_dev_services`, or it uses
    `docker compose` (or a helper with that name) and has a word that does it."""
    names, words = _names_in_body(function), set().union(*map(_words, function.body))
    if "remove_dev_services" in names or {"docker", "volume", "rm"} <= words:
        return True
    uses_compose = {"docker", "compose"} <= words or any("compose" in name.lower() for name in names)
    return uses_compose and bool(words & REMOVES_STATE)


def commands_that_remove_shared_state(found: list[Module]) -> list[str]:
    """Rule 5. A command removes shared state when its function does, or when
    it names a function of its file that does."""
    errors = []
    for module in found:
        functions = {node.name: node for node in module.tree.body if isinstance(node, ast.FunctionDef)}
        removers = {name for name, node in functions.items() if _removes_shared_state(node)}
        while True:
            more = {name for name, node in functions.items() if _names_in_body(node) & removers} - removers
            if not more:
                break
            removers |= more
        for name in sorted(removers & functions.keys()):
            command = _command(functions[name])
            if command is None:
                continue
            tool = next((keyword.value for keyword in command.keywords if keyword.arg == "tool"), None)
            if tool is None or "destructive" not in _words(tool):
                errors.append(
                    f"{module.path}:{functions[name].lineno}: the command `{name}` can remove a volume or a shared container; "
                    'give it `tool=angreal.ToolDescription(..., risk_level="destructive")`'
                )
    return errors


def _names_in_body(function: ast.FunctionDef) -> set[str]:
    return set().union(*(_names(statement) for statement in function.body))


def problems(root: Path) -> list[str]:
    """Each break of a rule, as `file:line: text`."""
    found = modules(root)
    return [
        *imports_of_lanes(found),
        *imports_of_step_files(found),
        *removals_of_the_dev_volume(found),
        *root_task_files(found),
        *commands_that_remove_shared_state(found),
    ]


def main() -> int:
    """Print each problem. The exit code is 1 when there is one."""
    errors = problems(Path(__file__).resolve().parents[1])
    for error in errors:
        print(f".angreal/{error}")
    print(f"harness structure: {len(errors)} problem(s)")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
