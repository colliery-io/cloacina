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

"""
Documentation tasks for Cloacina.

The docs are an Astro Starlight site in docs/, with the Colliery theme
starlight-aurora. They need Node 22 or later, and plissken 0.2.1 for the API
reference: `plissken render` writes it into docs/src/content/docs/reference/api/
(see plissken.toml). Those pages are not in git; CI renders them the same way.
"""

import difflib
import hashlib
import os
import shutil
import subprocess
import sys
from pathlib import Path

import angreal  # type: ignore

# Project root for accessing docs, etc. (one level up from .angreal)
PROJECT_ROOT = Path(angreal.get_root()).parent
DOCS_ROOT = PROJECT_ROOT / "docs"

# The plissken version CI uses (.github/workflows/docs.yml).
PLISSKEN_VERSION = "0.2.1"
# plissken has no --version flag. The binaries of the v0.2.1 release have these
# sha256 sums; a `cargo install` build is checked with `cargo install --list`.
PLISSKEN_SHA256 = {
    "ee88d4725c1b93e564fbf568d513401184e400b1ed243bee4cee2f15c7b37426",  # aarch64-apple-darwin
    "698903ec9017eeffa0b608153089099df1e22188a8edd281cd3cde81b60e1a83",  # x86_64-apple-darwin
    "414beb801ba0856c6423b894135e56e360d1ba0a932169cd379a99a288a6ce46",  # x86_64-unknown-linux-gnu
    "8f9c2853dc147940fe383aeff0012534b8e7b592414eaa25f61da34d4ab0edd0",  # x86_64-unknown-linux-musl
    "b97c6f68e436250e1dbaec54135fea614d0152ed9a47fddc9b777d18b1aa9087",  # aarch64-unknown-linux-gnu
}
PLISSKEN_INSTALL = (
    f"install plissken {PLISSKEN_VERSION} from "
    f"https://github.com/colliery-io/plissken/releases/tag/v{PLISSKEN_VERSION} "
    f"or with `cargo install plissken --version {PLISSKEN_VERSION} --locked`"
)

# Define command group
docs = angreal.command_group(name="docs", about="commands for documentation tasks")


def _is_cargo_install(plissken):
    cargo = shutil.which("cargo")
    if not cargo:
        return False
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    if Path(plissken).resolve() != (cargo_home / "bin" / "plissken").resolve():
        return False
    listed = subprocess.run(
        [cargo, "install", "--list"], capture_output=True, text=True, check=False
    ).stdout
    return f"plissken v{PLISSKEN_VERSION}:" in listed


def _plissken():
    """Render the API reference with plissken 0.2.1."""
    plissken = shutil.which("plissken")
    if not plissken:
        print(f"plissken not found: {PLISSKEN_INSTALL}", file=sys.stderr)
        return 1
    digest = hashlib.sha256(Path(plissken).read_bytes()).hexdigest()
    if digest not in PLISSKEN_SHA256 and not _is_cargo_install(plissken):
        print(f"{plissken} is not plissken {PLISSKEN_VERSION}: {PLISSKEN_INSTALL}", file=sys.stderr)
        return 1
    return subprocess.run([plissken, "render"], cwd=str(PROJECT_ROOT), check=False).returncode


def _npm(*args):
    npm = shutil.which("npm")
    if not npm:
        print("npm not found: install Node 22 or later", file=sys.stderr)
        return 1
    if not (DOCS_ROOT / "node_modules").exists():
        result = subprocess.run([npm, "ci", "--no-audit", "--no-fund"], cwd=str(DOCS_ROOT), check=False)
        if result.returncode != 0:
            return result.returncode
    return subprocess.run([npm, *args], cwd=str(DOCS_ROOT), check=False).returncode


@docs()
@angreal.command(
    name="clean",
    about="delete the built docs site (docs/dist)",
    when_to_use=["rebuilding docs", "fixing build issues"],
    when_not_to_use=["during active development"]
)
def clean():
    """Delete docs/dist and the Astro cache."""
    for path in (DOCS_ROOT / "dist", DOCS_ROOT / ".astro"):
        if path.exists():
            shutil.rmtree(path)
    return 0


@docs()
@angreal.command(
    name="serve",
    about="render the API reference and serve the docs site with live reload",
    when_to_use=["local development", "previewing docs", "testing documentation changes"],
    when_not_to_use=["production builds", "automated CI/CD"],
)
def serve():
    """Render the API reference (plissken 0.2.1), then serve the site with live reload."""
    return _plissken() or _npm("run", "dev")


@docs()
@angreal.command(
    name="api",
    about="render the API reference only (plissken render, plissken 0.2.1)",
    when_to_use=["after changing doc comments", "checking the API pages"],
    when_not_to_use=["building the whole site (use build)"],
)
def api():
    """Write the API pages and _sidebar.mjs into docs/src/content/docs/reference/api/.

    Fails when plissken is missing or is not 0.2.1. The pages are git-ignored.
    """
    return _plissken()


@docs()
@angreal.command(
    name="spec-check",
    about="verify the committed OpenAPI spec matches a fresh emit-openapi (CI drift gate)",
    when_to_use=["CI", "after changing server routes or DTOs", "before tagging a release"],
    when_not_to_use=["regenerating the spec — run emit-openapi and commit instead"]
)
def spec_check():
    """Diff docs/public/openapi.json against a freshly emitted spec.

    The committed spec is the public API contract (CLOACINA-T-0643 / NFR-001).
    Any change to server routes or cloacina-api-types DTOs must be
    accompanied by a regenerated spec:

        cargo run -p cloacina-server --bin cloacina-server -- emit-openapi \\
            > docs/public/openapi.json
    """
    committed_path = PROJECT_ROOT / "docs" / "public" / "openapi.json"
    if not committed_path.exists():
        print(f"Committed spec missing: {committed_path}", file=sys.stderr)
        return 1

    print("Emitting OpenAPI spec from cloacina-server...")
    try:
        result = subprocess.run(
            ["cargo", "run", "-q", "-p", "cloacina-server",
             "--bin", "cloacina-server", "--", "emit-openapi"],
            check=True,
            capture_output=True,
            text=True,
            cwd=str(PROJECT_ROOT),
        )
    except subprocess.CalledProcessError as e:
        print(f"emit-openapi failed: {e}", file=sys.stderr)
        print(e.stderr, file=sys.stderr)
        return e.returncode

    fresh = result.stdout
    committed = committed_path.read_text()

    if fresh.rstrip("\n") == committed.rstrip("\n"):
        print("OpenAPI spec is in sync.")
        return 0

    print("OpenAPI SPEC DRIFT — committed docs/public/openapi.json does not "
          "match emit-openapi output:\n", file=sys.stderr)
    diff = difflib.unified_diff(
        committed.splitlines(keepends=True),
        fresh.splitlines(keepends=True),
        fromfile="docs/public/openapi.json (committed)",
        tofile="emit-openapi (fresh)",
    )
    sys.stderr.writelines(diff)
    print("\nRegenerate with:\n  cargo run -p cloacina-server --bin "
          "cloacina-server -- emit-openapi > docs/public/openapi.json",
          file=sys.stderr)
    return 1


def _flag_reference():
    """The module scripts/flag_reference.py (standard library only)."""
    scripts = str(PROJECT_ROOT / "scripts")
    if scripts not in sys.path:
        sys.path.insert(0, scripts)
    import flag_reference

    return flag_reference


@docs()
@angreal.command(
    name="flags",
    about="write the flag reference pages from the clap commands of the four binaries",
    when_to_use=["after changing a flag, its help text or its default", "CI (with --check)"],
    when_not_to_use=["editing the hand-written CLI or configuration pages"],
)
@angreal.argument(name="check", long="check", is_flag=True, takes_value=False,
                  help="write nothing; fail when a JSON file or a page differs from the code")
def flags(check=False):
    """Build cloacina-server, cloacinactl, cloacina-agent and cloacina-compiler
    (debug, one cargo run), run `<binary> emit-flags` of each, and write
    docs/flags/<binary>.json and the pages server-flags.md, cloacinactl-flags.md,
    agent-flags.md and compiler-flags.md of docs/src/content/docs/reference/.
    The release gate reads docs/flags/cloacina-server.json.
    """
    fr = _flag_reference()
    root = str(PROJECT_ROOT)
    try:
        texts = fr.emit_all(root)
    except (RuntimeError, subprocess.CalledProcessError) as e:
        print(f"emit-flags failed: {e}", file=sys.stderr)
        return 1
    if not check:
        for path in fr.write(root, texts):
            print(f"wrote {path}")
        return 0
    bad = fr.differences(root, texts)
    if not bad:
        print("The flag reference is in sync with the code.")
        return 0
    for path in bad:
        print(f"differs from the code: {path}", file=sys.stderr)
    print(f"\nWrite them again with:\n  {fr.REGENERATE}", file=sys.stderr)
    return 1


AUTHZ_DOC_TEST = "routes::authz::tests::the_authorization_reference_page_holds_the_generated_tables"


@docs()
@angreal.command(
    name="authz-table-check",
    about="verify the authorization reference page holds the route and role tables generated from the code",
    when_to_use=["CI", "after changing the authorization table (routes/authz.rs)"],
    when_not_to_use=["rewriting the page — run the test with CLOACINA_UPDATE_AUTHZ_DOC=1 and commit"]
)
def authz_table_check():
    """Run the test that compares the tables of
    docs/src/content/docs/reference/authorization.md with the
    authorization table of cloacina-server (CLOACINA-T-1055).

    To rewrite the page after a change to the table:

        CLOACINA_UPDATE_AUTHZ_DOC=1 cargo test -p cloacina-server --lib \\
            the_authorization_reference_page
    """
    result = subprocess.run(
        ["cargo", "test", "-p", "cloacina-server", "--lib", "--", "--exact", AUTHZ_DOC_TEST],
        capture_output=True,
        text=True,
        cwd=str(PROJECT_ROOT),
        check=False,
    )
    # A renamed test would match nothing and exit 0: ask for the one pass.
    if result.returncode == 0 and "1 passed" in result.stdout:
        print("The authorization reference page is in sync with the authorization table.")
        return 0
    print(result.stdout, file=sys.stderr)
    print(result.stderr, file=sys.stderr)
    print("\nThe authorization reference page and the authorization table differ. Rewrite the page with:\n"
          "  CLOACINA_UPDATE_AUTHZ_DOC=1 cargo test -p cloacina-server --lib the_authorization_reference_page",
          file=sys.stderr)
    return 1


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
    """Run .angreal/ste_check.py. The rules are in the Kairos document
    CLOACINA-D-0020. The check fails when a page has more findings than its
    count in docs/ste-baseline.json, or a Rust file of crates/*/src/ has more
    findings in its doc comments than its count in
    docs/ste-baseline-source.json. It also fails when a file has fewer
    findings than its count: lower the count with --update."""
    args = [sys.executable, str(PROJECT_ROOT / ".angreal" / "ste_check.py")]
    if report:
        args += ["--report", report]
    if update:
        args.append("--update")
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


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
    args = [sys.executable, str(PROJECT_ROOT / "scripts" / "check_docs_coverage.py")]
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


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
    args = [sys.executable, str(PROJECT_ROOT / "scripts" / "check_install_address.py")]
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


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
    args = [sys.executable, str(PROJECT_ROOT / "scripts" / "check_package_links.py")]
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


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
    args = [sys.executable, str(PROJECT_ROOT / "scripts" / "check_cloaca_extras.py")]
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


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
    args = [sys.executable, str(PROJECT_ROOT / "scripts" / "check_package_license.py")]
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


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
    args = [sys.executable, str(PROJECT_ROOT / "scripts" / "check_package_authors.py")]
    return subprocess.run(args, cwd=str(PROJECT_ROOT), check=False).returncode


@docs()
@angreal.command(
    name="build",
    about="render the API reference and build the docs site into docs/dist",
    when_to_use=["CI/CD pipelines", "checking that each page builds"],
    when_not_to_use=["active development (use serve)"],
)
def build():
    """Render the API reference (plissken 0.2.1), then build the site into docs/dist."""
    return _plissken() or _npm("run", "build")
