#!/usr/bin/env python3
# Copyright 2026 Cloacina Contributors
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

"""A migration on the base branch does not change (CLOACINA-T-1401).

Diesel runs a migration once per schema and records only its version. A
migration that changes after it ran on a database is not run again there:
that database keeps the old shape, and nothing reports it. So a change of
schema is a new migration, never an edit of one that is on the base branch.

This check reads every file under the migration folders at the base commit
and at HEAD. It fails when a file of the base is changed or gone at HEAD.
A new file passes. A file that exists only at the base and not at HEAD is
also reported, so a removed migration is a failure too.

Usage: check_migrations_frozen.py BASE [--self-test]
BASE is a commit or ref that git can read (fetch it first in a shallow
checkout).
"""

import subprocess
import sys

MIGRATIONS = "crates/cloacina-storage/src/database/migrations"
# The folder in a commit before CLOACINA-T-1680. A base commit can have it.
OLD_MIGRATIONS = "crates/cloacina/src/database/migrations"


def in_folder(path):
    """The path of a migration file below its folder, the same for both folders."""
    for folder in (MIGRATIONS, OLD_MIGRATIONS):
        if path.startswith(f"{folder}/"):
            return path[len(folder) + 1:]
    raise ValueError(f"{path} is not below a migration folder")


def tree(ref):
    """{path below the migration folder: blob id} of the migration files at `ref`."""
    out = subprocess.run(
        ["git", "ls-tree", "-r", "--full-tree", ref, "--", MIGRATIONS, OLD_MIGRATIONS],
        capture_output=True, text=True, check=True,
    ).stdout
    files = {}
    for line in out.splitlines():
        meta, _, path = line.partition("\t")
        files[in_folder(path)] = meta.split()[2]
    return files


def changed(base, head):
    """Messages for each file of `base` that `head` changed or removed."""
    problems = []
    for path, blob in sorted(base.items()):
        if path not in head:
            problems.append(f"{path}: removed; a migration on the base branch stays")
        elif head[path] != blob:
            problems.append(f"{path}: changed; write a new migration instead")
    return problems


def self_test():
    base = {"m/001/up.sql": "a", "m/002/up.sql": "b"}
    assert changed(base, dict(base)) == []
    assert changed(base, {**base, "m/003/up.sql": "c"}) == []
    assert changed(base, {"m/001/up.sql": "a", "m/002/up.sql": "x"}) == [
        "m/002/up.sql: changed; write a new migration instead"
    ]
    assert changed(base, {"m/001/up.sql": "a"}) == [
        "m/002/up.sql: removed; a migration on the base branch stays"
    ]
    assert in_folder(f"{MIGRATIONS}/sqlite/001/up.sql") == "sqlite/001/up.sql"
    assert in_folder(f"{OLD_MIGRATIONS}/sqlite/001/up.sql") == "sqlite/001/up.sql"
    print("check_migrations_frozen: self-test ok")


def main(argv):
    if "--self-test" in argv:
        self_test()
        return 0
    if len(argv) != 2:
        print(__doc__)
        return 2
    problems = changed(tree(argv[1]), tree("HEAD"))
    for problem in problems:
        print(f"FAIL {problem}")
    if problems:
        print(f"{len(problems)} migration file(s) of {argv[1]} changed (CLOACINA-T-1401)")
        return 1
    print(f"migrations: no file of {argv[1]} changed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
