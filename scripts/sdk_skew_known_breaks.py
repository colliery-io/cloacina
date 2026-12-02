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

"""Known breaks of the SDK skew job (CLOACINA-T-1086, CLOACINA-T-1296).

The nightly job `sdk-skew` runs the contract suites of the last release's
clients against the server of the head. A minor may change an answer on
purpose, with a "Changed (breaking)" line in the CHANGELOG. Each such change
is listed here once for each client suite it breaks: the check in the
previous release's suite that expected the old answer is rewritten to expect
the new one. Every other check of the suite runs as it was released.

    python3 -I scripts/sdk_skew_known_breaks.py --previous-tag v0.12.0 --previous-root previous

An entry applies while the previous release is of its minor (`clients`). The
text it replaces must be found exactly once, or the step fails: a list that
no longer matches the suite it edits is an error, not a silent skip. Once the
previous release is of a later minor, the entry no longer applies and the
step warns: remove it.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

# Each entry: the minor of the clients it edits, the change (CHANGELOG), the
# file of the previous release's tree, the text of the check, and its
# replacement.
KNOWN_BREAKS = [
    {
        "clients": "0.12",
        "change": "CLOACINA-T-1122: deleting a package or version that does not exist answers 404",
        "file": "crates/cloacina-client/tests/contract.rs",
        "old": (
            '    // Documented contract decision (T-0645): unregister is idempotent.\n'
            '    let deleted = client\n'
            '        .delete_workflow("does-not-exist", "0.0.0", None)\n'
            '        .await\n'
            '        .expect("idempotent delete");\n'
            '    assert_eq!(deleted.status, "deleted");\n'
        ),
        "new": (
            '    // Known break 0.12 -> 0.13 (CLOACINA-T-1296): a missing package is a 404.\n'
            '    let deleted = client\n'
            '        .delete_workflow("does-not-exist", "0.0.0", None)\n'
            '        .await;\n'
            '    assert!(\n'
            '        matches!(deleted, Err(ClientError::NotFound(_))),\n'
            '        "deleting a missing package must answer 404"\n'
            '    );\n'
        ),
    },
    {
        "clients": "0.12",
        "change": "CLOACINA-T-1122: deleting a package or version that does not exist answers 404",
        "file": "clients/python/tests/test_contract.py",
        "old": (
            '    # Documented contract decision (T-0645): unregister is idempotent.\n'
            '    deleted = client.delete_workflow("does-not-exist", "0.0.0")\n'
            '    assert deleted.status == "deleted"\n'
        ),
        "new": (
            '    # Known break 0.12 -> 0.13 (CLOACINA-T-1296): a missing package is a 404.\n'
            '    with pytest.raises(CloacinaApiError) as exc:\n'
            '        client.delete_workflow("does-not-exist", "0.0.0")\n'
            '    assert exc.value.status == 404\n'
        ),
    },
    {
        "clients": "0.12",
        "change": "CLOACINA-T-1122: deleting a package or version that does not exist answers 404",
        "file": "clients/typescript/test/contract.test.ts",
        "old": (
            '    const deleted = await client.deleteWorkflow("does-not-exist", "0.0.0");\n'
            '    expect(deleted.status).toBe("deleted");\n'
            '    expect(deleted.package_name).toBe("does-not-exist");\n'
        ),
        "new": (
            '    // Known break 0.12 -> 0.13 (CLOACINA-T-1296): a missing package is a 404.\n'
            '    const err = await client\n'
            '      .deleteWorkflow("does-not-exist", "0.0.0")\n'
            '      .then(() => null)\n'
            '      .catch((e: unknown) => e);\n'
            '    expect(err).toBeInstanceOf(CloacinaApiError);\n'
            '    expect((err as CloacinaApiError).status).toBe(404);\n'
        ),
    },
]


def minor_of(version: str) -> str:
    """`v0.12.3` or `0.12.3` -> `0.12`."""
    match = re.match(r"v?(\d+)\.(\d+)\.\d+", version.strip())
    if not match:
        raise ValueError(f"not a release version: {version!r}")
    return f"{match.group(1)}.{match.group(2)}"


def minor_key(minor: str) -> tuple[int, int]:
    major, minor_number = minor.split(".")
    return int(major), int(minor_number)


def apply(previous_tag: str, previous_root: Path, breaks=None, out=print) -> list[str]:
    """Rewrite the checks of the known breaks of the previous release's
    minor. Returns the problems; an empty list means every entry that
    applies was applied."""
    breaks = KNOWN_BREAKS if breaks is None else breaks
    previous = minor_of(previous_tag)
    problems = []
    for entry in breaks:
        where = f"{entry['file']} ({entry['change']})"
        if entry["clients"] != previous:
            if minor_key(entry["clients"]) < minor_key(previous):
                out(f"::warning::known break for {entry['clients']} clients no longer applies "
                    f"(previous release {previous_tag}): remove it from "
                    f"scripts/sdk_skew_known_breaks.py: {where}")
            continue
        path = previous_root / entry["file"]
        if not path.is_file():
            problems.append(f"{where}: the file is not in the previous release's tree")
            continue
        text = path.read_text()
        count = text.count(entry["old"])
        if count != 1:
            problems.append(f"{where}: the check was found {count} times, expected once")
            continue
        path.write_text(text.replace(entry["old"], entry["new"]))
        out(f"::notice::known break, {previous_tag} clients against the head's server: {where}")
    return problems


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--previous-tag", required=True, help="the last release tag, e.g. v0.12.0")
    parser.add_argument("--previous-root", required=True,
                        help="the checkout of that tag, whose suites are edited")
    args = parser.parse_args(argv)
    problems = apply(args.previous_tag, Path(args.previous_root))
    for problem in problems:
        print(f"::error::{problem}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
