#!/usr/bin/env python3
"""Each test file of the scripts and of the angreal tasks is run by a CI step (CLOACINA-T-1658).

Two test files of the angreal task code were run by no workflow. A test that
no job runs gives no protection.

The check lists each `test_*.py` that git tracks under `.angreal/` and
`scripts/tests/`. It fails when no command of a workflow in
`.github/workflows/` runs the file. A command runs a file in one of two ways:

- the command names the path of the file;
- the command names a runner of RUNNERS, and the file is in the folder of
  that runner. A runner loads each `test_*.py` of its own folder.

A comment line of a workflow is not a command.

    python3 scripts/check_test_files_run.py

Standard library only, and no network.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ".github/workflows"
FOLDERS = (".angreal/", "scripts/tests/")
# A runner, and the folder whose `test_*.py` files it loads.
RUNNERS = {
    ".angreal/harness/tests/run.py": ".angreal/harness/tests/",
    ".angreal/test/bdd/suite/tests/run.py": ".angreal/test/bdd/suite/tests/",
}
# How a runner finds the files of its folder: one of these texts is in it.
RUNNER_LOADS = ('name.startswith("test_") and name.endswith(".py")', 'HERE.glob("test_*.py")')


def is_test_file(path: str) -> bool:
    name = path.rsplit("/", 1)[-1]
    return path.startswith(FOLDERS) and name.startswith("test_") and name.endswith(".py")


def tracked(root: Path) -> list[str]:
    """Each file that git tracks."""
    return subprocess.run(["git", "ls-files"], cwd=root, check=True,
                          capture_output=True, text=True).stdout.splitlines()


def commands(workflow: str) -> str:
    """The text of a workflow with no comment line."""
    return "\n".join(line for line in workflow.splitlines()
                     if not line.lstrip().startswith("#"))


def names(text: str, path: str) -> bool:
    """True when the text has `path` as a whole path, not as a part of a longer one."""
    return re.search(rf"(?<![\w./-]){re.escape(path)}(?![\w./-])", text) is not None


def not_run(files: list[str], workflows: dict[str, str]) -> list[str]:
    """Each test file of `files` that no command of `workflows` runs."""
    text = "\n".join(commands(workflow) for workflow in workflows.values())
    folders = [folder for runner, folder in RUNNERS.items() if names(text, runner)]
    return [path for path in sorted(files)
            if is_test_file(path)
            and not names(text, path)
            and path.rsplit("/", 1)[0] + "/" not in folders]


def main(root: Path = ROOT) -> int:
    files = [path for path in tracked(root) if is_test_file(path)]
    workflows = {path.name: path.read_text()
                 for path in sorted((root / WORKFLOWS).glob("*.yml"))}
    missing = not_run(files, workflows)
    for path in missing:
        print(f"FAIL {path}: no step of a workflow in {WORKFLOWS} runs this test file")
    if missing:
        return 1
    print(f"OK {len(files)} test files, each one run by a workflow step")
    return 0


if __name__ == "__main__":
    sys.exit(main())
