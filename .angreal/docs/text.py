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

"""Checks of the text of the docs: Simplified Technical English, a row for
each name that the code has, and the addresses, links and manifests that the
docs and the packages give."""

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
    docs/ste-baseline-source.json. It also fails when a file has fewer
    findings than its count: lower the count with --update."""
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


def _script(name: str) -> int:
    """Run a check of `scripts/` and give its exit code."""
    args = [sys.executable, str(REPO_ROOT / "scripts" / name)]
    return subprocess.run(args, cwd=str(REPO_ROOT), check=False).returncode


@docs()
@angreal.command(
    name="install-address",
    about="check that the address of the install command answers with the install script",
    when_to_use=["CI", "after a change of the install command in the README or the docs"],
    when_not_to_use=["working with no network"],
)
def install_address():
    """Run scripts/check_install_address.py (CLOACINA-T-1601). It fails when
    the install address does not answer, or a file gives a different one."""
    return _script("check_install_address.py")


@docs()
@angreal.command(
    name="package-links",
    about="check that each link in the Helm chart files and the Python package files answers",
    when_to_use=["CI", "after a change of a link in a chart, pyproject.toml or the PyPI description"],
    when_not_to_use=["working with no network"],
)
def package_links():
    """Run scripts/check_package_links.py (CLOACINA-T-1616). It fails when a
    link in the chart files or the Python package files does not answer."""
    return _script("check_package_links.py")


@docs()
@angreal.command(
    name="cloaca-extras",
    about="check that no file names an extra of the cloaca package that does not exist",
    when_to_use=["CI", "after a change of an install line of cloaca in the docs or the examples"],
    when_not_to_use=[],
)
def cloaca_extras():
    """Run scripts/check_cloaca_extras.py (CLOACINA-T-1647). It fails when a
    file names `cloaca[<extra>]` with an extra that the manifest does not declare."""
    return _script("check_cloaca_extras.py")


@docs()
@angreal.command(
    name="package-license",
    about="check that each manifest states the license of the workspace",
    when_to_use=["CI", "after a change of a license field, a classifier or a new manifest"],
    when_not_to_use=[],
)
def package_license():
    """Run scripts/check_package_license.py (CLOACINA-T-1646). It fails when a
    manifest states a license that is not the license of the workspace."""
    return _script("check_package_license.py")


@docs()
@angreal.command(
    name="package-authors",
    about="check that no manifest names an author email",
    when_to_use=["CI", "after a change of the authors or the maintainers of a manifest, or a new manifest"],
    when_not_to_use=[],
)
def package_authors():
    """Run scripts/check_package_authors.py (CLOACINA-T-1649). It fails when
    the authors or the maintainers of a manifest have an email address."""
    return _script("check_package_authors.py")
