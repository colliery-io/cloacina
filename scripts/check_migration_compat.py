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

"""Migration lint: a migration leaves the previous minor's server working
(CLOACINA-T-1087).

During a rolling upgrade the server of the previous minor runs on the schema
that the new minor migrated. A migration of minor N leaves a server of minor
N-1 working, with no SQL error and no wrong result:

1. Add only: tables, nullable columns, columns with a default, indexes.
2. No drop or rename of a table or column that N-1 reads or writes. It goes
   in N+1, with a "Changed (breaking)" entry in CHANGELOG.md.
3. No NOT NULL without a default on a table N-1 writes; no SET NOT NULL.
4. No new unique index or constraint that N-1's writes can break.
5. No new meaning for a column or row state that N-1 reads.
6. New code reads the values N-1 writes and the columns it does not clear.

This check reads each up.sql (PostgreSQL and SQLite) from migration 072 on
and fails on a statement that the previous minor's server may not survive:

- DROP TABLE, DROP COLUMN, RENAME;
- SET NOT NULL;
- ADD COLUMN ... NOT NULL without DEFAULT;
- CREATE UNIQUE INDEX, ADD CONSTRAINT.

A file passes with such a statement when it has a line
`-- compat: <why the previous minor keeps working, or the changelog entry>`.

From migration 120 on it also fails on a fill of a table that grows with the
runs (CLOACINA-T-1725): an UPDATE of it, or an INSERT ... SELECT into it or
into a copy of it. All pending migrations run in one transaction, so the fill
keeps its lock to the commit, and each read and write of the runs waits. Such
a file passes when the reason in its `-- compat:` line gives the time of the
fill, measured on a large table: `-- compat: 44 s at 1 million runs, ...`.

Rules 5 and 6 cannot be linted: the nightly previous-minor job (the last
release's tests on a schema the head migrated) and the upgrade test check
them.

Usage: check_migration_compat.py [--self-test] [FILE ...]
With no FILE, every linted migration of the repository.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MIGRATIONS = ROOT / "crates" / "cloacina-storage" / "src" / "database" / "migrations"
# Migrations before this number are from before the rule.
FIRST_LINTED = 72

# The migrations before this number were on `main` before the rule for fills.
FIRST_FILL_LINTED = 120

COMPAT_LINE = re.compile(r"^\s*--\s*compat:\s*\S", re.IGNORECASE | re.MULTILINE)
# The reason: the text of the compat line and of the comment lines after it.
COMPAT_REASON = re.compile(
    r"^\s*--\s*compat:(.*(?:\n\s*--.*)*)", re.IGNORECASE | re.MULTILINE
)
MEASURED_TIME = re.compile(
    r"\b\d+(?:\.\d+)?\s*(?:ms|s|seconds?|min|minutes?)\b", re.IGNORECASE
)

# The tables that grow with the runs: the ones the retention removes rows of
# (`RunHistoryDeleted::per_table`), which the self-test compares, and the
# firings of the reactors, which have a retention of their own.
RETENTION = ROOT / "crates" / "cloacina-service-dal" / "src" / "retention.rs"
GROWS_WITH_RUNS = (
    "workflow_executions",
    "task_executions",
    "task_execution_metadata",
    "contexts",
    "execution_events",
    "recovery_events",
    "schedule_executions",
    "delivery_outbox",
    "workflow_execution_package_pins",
    "task_attempt_errors",
    "task_attempt_outputs",
    "reactor_firings",
)

# The table of a statement, with or without a schema and quotes.
TABLE = r'(?:"?\w+"?\s*\.\s*)?"?(\w+)"?'
UPDATE = re.compile(rf"\bUPDATE\s+(?:ONLY\s+|OR\s+\w+\s+)?{TABLE}")
INSERT = re.compile(rf"\bINSERT\s+(?:OR\s+\w+\s+)?INTO\s+{TABLE}")

FORBIDDEN = [
    (re.compile(r"\bDROP\s+TABLE\b"), "DROP TABLE"),
    (re.compile(r"\bDROP\s+COLUMN\b"), "DROP COLUMN"),
    (re.compile(r"\bRENAME\b"), "RENAME"),
    (re.compile(r"\bSET\s+NOT\s+NULL\b"), "SET NOT NULL"),
    (re.compile(r"\bCREATE\s+UNIQUE\s+INDEX\b"), "CREATE UNIQUE INDEX"),
    (re.compile(r"\bADD\s+CONSTRAINT\b"), "ADD CONSTRAINT"),
]

ADD_COLUMN = re.compile(r"\bADD\s+(?:COLUMN\s+)?(?!CONSTRAINT\b)")


def statements(sql: str) -> list[str]:
    """The statements of `sql`, comments out, upper case, one space."""
    no_comments = re.sub(r"--[^\n]*", "", sql)
    no_comments = re.sub(r"/\*.*?\*/", "", no_comments, flags=re.DOTALL)
    out = []
    for raw in no_comments.split(";"):
        text = " ".join(raw.split()).upper()
        if text:
            out.append(text)
    return out


def findings(sql: str) -> list[str]:
    """What the lint refuses in `sql`, before the `-- compat:` override."""
    found = []
    for statement in statements(sql):
        for pattern, name in FORBIDDEN:
            if pattern.search(statement):
                found.append(f"{name}: {statement}")
        if statement.startswith("ALTER TABLE"):
            for column in ADD_COLUMN.split(statement)[1:]:
                if re.search(r"\bNOT\s+NULL\b", column) and not re.search(
                    r"\bDEFAULT\b", column
                ):
                    found.append(f"ADD COLUMN NOT NULL without DEFAULT: {statement}")
    return found


def grows_with_runs(table: str) -> bool:
    """True for a table that grows with the runs, and for a copy of one: a
    table rebuild writes `task_executions_new` and renames it."""
    name = table.lower()
    return any(name == t or name.startswith(f"{t}_") for t in GROWS_WITH_RUNS)


def fills(sql: str) -> list[str]:
    """The statements of `sql` that fill a table that grows with the runs."""
    found = []
    for statement in statements(sql):
        tables = UPDATE.findall(statement)
        insert = INSERT.search(statement)
        if insert and re.search(r"\bSELECT\b", statement[insert.end():]):
            tables.append(insert.group(1))
        found += [
            f"fill of {table.lower()}: {statement}"
            for table in tables
            if grows_with_runs(table)
        ]
    return found


def has_measured_time(sql: str) -> bool:
    return any(MEASURED_TIME.search(m.group(1)) for m in COMPAT_REASON.finditer(sql))


def check(sql: str) -> list[str]:
    if COMPAT_LINE.search(sql):
        return []
    return findings(sql)


def check_fills(sql: str) -> list[str]:
    return [] if has_measured_time(sql) else fills(sql)


def lints_fills(path: Path) -> bool:
    """False for a migration from before the rule. A file that is in no
    numbered folder is checked."""
    match = re.match(r"^(\d+)_", path.absolute().parent.name)
    return not match or int(match.group(1)) >= FIRST_FILL_LINTED


def linted_files() -> list[Path]:
    files = []
    for backend in ("postgres", "sqlite"):
        for folder in sorted((MIGRATIONS / backend).iterdir()):
            match = re.match(r"^(\d+)_", folder.name)
            if not match or int(match.group(1)) < FIRST_LINTED:
                continue
            up = folder / "up.sql"
            if up.is_file():
                files.append(up)
    return files


def self_test() -> int:
    cases = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL);", True),
        ("ALTER TABLE t ADD COLUMN c TEXT;", True),
        ("ALTER TABLE t ADD COLUMN c INTEGER NOT NULL DEFAULT 5;", True),
        ("CREATE INDEX IF NOT EXISTS i ON t (c);", True),
        ("-- DROP TABLE in a comment\nALTER TABLE t ADD COLUMN c TEXT;", True),
        ("DROP TABLE t;", False),
        ("ALTER TABLE t DROP COLUMN c;", False),
        ("ALTER TABLE t RENAME COLUMN a TO b;", False),
        ("ALTER TABLE t ALTER COLUMN c SET NOT NULL;", False),
        ("ALTER TABLE t ADD COLUMN c INTEGER NOT NULL;", False),
        ("ALTER TABLE t ADD c INTEGER NOT NULL;", False),
        (
            "ALTER TABLE t ADD COLUMN a INT NOT NULL DEFAULT 1, ADD COLUMN b INT NOT NULL;",
            False,
        ),
        ("CREATE UNIQUE INDEX u ON t (c);", False),
        ("ALTER TABLE t ADD CONSTRAINT k UNIQUE (c);", False),
        ("-- compat: the previous minor never reads t\nDROP TABLE t;", True),
    ]
    fill = "UPDATE workflow_executions SET a = b;"
    fill_cases = [
        (fill, False),
        ("-- compat: 44 s at 1 million runs, and the notes say so\n" + fill, True),
        ("-- compat: measured on 1 million runs, on a table with\n-- all indexes: 1.5 s.\n" + fill, True),
        ("-- compat: the previous minor does not read a\n" + fill, False),
        ("-- 44 s at 1 million runs\n" + fill, False),
        ("UPDATE workflow_packages SET a = b;", True),
        ("INSERT INTO agent_pools (name) SELECT 'default';", True),
        ('update only "public"."task_executions" set a = b;', False),
        ("WITH x AS (SELECT 1) UPDATE contexts SET a = b;", False),
        ("INSERT INTO task_attempt_errors (id) SELECT id FROM task_executions;", False),
        ("INSERT INTO task_executions_new SELECT * FROM task_executions;", False),
        ("INSERT INTO execution_events (id) VALUES (1);", True),
        ("ALTER TABLE workflow_executions ADD COLUMN c TEXT;", True),
        ("CREATE INDEX i ON workflow_executions (c);", True),
        (
            "CREATE TRIGGER t BEFORE UPDATE ON task_executions "
            "FOR EACH ROW EXECUTE FUNCTION f();",
            True,
        ),
        ("-- UPDATE contexts SET a = b;\nCREATE TABLE t (id INTEGER);", True),
    ]
    failed = 0
    for lint, lint_cases in ((check, cases), (check_fills, fill_cases)):
        for sql, passes in lint_cases:
            got = not lint(sql)
            if got != passes:
                failed += 1
                print(f"self-test: expected {'pass' if passes else 'fail'}: {sql!r}")
    for number, linted in (("119", False), ("120", True)):
        if lints_fills(Path("postgres") / f"{number}_x" / "up.sql") != linted:
            failed += 1
            print(f"self-test: migration {number}: fills linted is not {linted}")
    per_table = RETENTION.read_text().split("fn per_table", 1)[1].split("\n    }\n", 1)[0]
    removed = re.findall(r'"(\w+)"', per_table)
    missing = sorted(set(removed) - set(GROWS_WITH_RUNS))
    if missing or not removed:
        failed += 1
        print(f"self-test: the retention removes rows of {missing}: add them to GROWS_WITH_RUNS")
    if failed:
        print(f"self-test: {failed} case(s) wrong")
        return 1
    print(f"self-test: {len(cases) + len(fill_cases) + 3} cases right")
    return 0


def main(argv: list[str]) -> int:
    if argv and argv[0] == "--self-test":
        return self_test()
    files = [Path(a) for a in argv] if argv else linted_files()
    bad = 0
    bad_fills = 0
    for path in files:
        sql = path.read_text()
        name = path.relative_to(ROOT) if path.is_relative_to(ROOT) else path
        for finding in check(sql):
            bad += 1
            print(f"{name}: {finding}")
        for finding in check_fills(sql) if lints_fills(path) else []:
            bad_fills += 1
            print(f"{name}: {finding}")
    if bad:
        print(
            f"\n{bad} statement(s) the previous minor's server may not survive. "
            "Move the removal one minor later, or add a line "
            "`-- compat: <why the previous minor keeps working>` to the file "
            "(CLOACINA-T-1087)."
        )
    if bad_fills:
        print(
            f"\n{bad_fills} fill(s) of a table that grows with the runs. All pending "
            "migrations run in one transaction, so the lock of the fill stays to "
            "the commit, and each read and write of the runs waits. Leave the old "
            "rows as they are, and let the code read them. If the fill must stay, "
            "add a line `-- compat: <the time measured on a large table, and why "
            "the fill is needed>` to the file (CLOACINA-T-1725)."
        )
    if bad or bad_fills:
        return 1
    print(f"migration compat: {len(files)} up.sql file(s) checked")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
