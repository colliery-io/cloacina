# Copyright 2024 Cloacina Contributors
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

"""Checks of the text of the docs: Simplified Technical English, and a row for
each name that the code has."""

import subprocess
import sys

import angreal  # type: ignore
from harness.paths import REPO_ROOT

docs = angreal.command_group(name="docs", about="commands for documentation tasks")


@docs()
@angreal.command(
    name="ste",
    about="check the docs and doc comments against the Simplified Technical English rules",
    when_to_use=["CI", "after editing a page of tutorials/, how-to/ or reference/",
                 "after editing doc comments in crates/*/src/"],
    when_not_to_use=["explanation/ pages (not in scope)"],
)
@angreal.argument(name="report", long="report", takes_value=True, required=False,
                  help="list each finding of this file or folder (a page under "
                       "docs/src/content/docs/, or a path under crates/)")
@angreal.argument(name="update", long="update", is_flag=True, takes_value=False,
                  help="write docs/ste-baseline.json and docs/ste-baseline-source.json again")
def ste(report=None, update=False):
    """Run .angreal/docs/ste_check.py. The rules are in the Kairos document
    CLOACINA-D-0020. The check fails when a page has more findings than its
    count in docs/ste-baseline.json, or a Rust file of crates/*/src/ has more
    findings in its doc comments than its count in
    docs/ste-baseline-source.json."""
    args = [sys.executable, str(REPO_ROOT / ".angreal" / "docs" / "ste_check.py")]
    if report:
        args += ["--report", report]
    if update:
        args.append("--update")
    return subprocess.run(args, cwd=str(REPO_ROOT), check=False).returncode


@docs()
@angreal.command(
    name="coverage",
    about="check that each env variable, audit action and API error code has a docs row",
    when_to_use=["CI", "after adding an env variable, an audit action or an error code"],
    when_not_to_use=["checking page style (use docs ste)"],
)
def coverage():
    """Run scripts/check_docs_coverage.py (CLOACINA-T-1275). It fails when a
    name in the code has no row in its reference page."""
    args = [sys.executable, str(REPO_ROOT / "scripts" / "check_docs_coverage.py")]
    return subprocess.run(args, cwd=str(REPO_ROOT), check=False).returncode
