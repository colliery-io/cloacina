"""helm docs — the README of each chart, from its values (CLOACINA-T-1273)."""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import angreal  # type: ignore
from harness.k3s import CHART_DIR
from harness.paths import REPO_ROOT
from harness.processes import require_tool, run

from .render import AGENT_CHART_DIR

helm = angreal.command_group(name="helm", about="commands for Helm chart testing")

# The helm-docs release the READMEs are written with. CI installs the same
# release (the "Repository Checks" job of .github/workflows/ci.yml); another
# release can write a different table.
HELM_DOCS_VERSION = "1.14.2"
DOC_CHARTS = (CHART_DIR, AGENT_CHART_DIR)


def _helm_docs(search_root: Path, charts) -> None:
    """Run helm-docs on `charts`, each a chart folder under `search_root`."""
    run([
        "helm-docs",
        "--chart-search-root", str(search_root),
        "--chart-to-generate", ",".join(str(c) for c in charts),
        "--sort-values-order", "file",
        "--skip-version-footer",
        "--log-level", "warning",
    ])


@helm()
@angreal.command(
    name="docs",
    about="write each chart's README.md from its README.md.gotmpl and values.yaml (helm-docs)",
    when_to_use=["after changing a values.yaml comment or a README.md.gotmpl", "CI (with --check)"],
    when_not_to_use=["editing README.md by hand: edit README.md.gotmpl or values.yaml"],
)
@angreal.argument(name="check", long="check", is_flag=True, takes_value=False,
                  help="write nothing; fail when a README.md differs from what helm-docs writes")
def helm_docs(check=False):
    """Write charts/cloacina-server/README.md and charts/cloacina-agent/README.md.

    helm-docs fills the values table from the `# --` comments of values.yaml
    into README.md.gotmpl. With --check the charts are copied to a temporary
    folder, helm-docs runs there, and the task fails when a README.md of the
    repository differs.
    """
    require_tool(
        "helm-docs",
        f"install helm-docs {HELM_DOCS_VERSION} from "
        "https://github.com/norwoodj/helm-docs/releases",
    )
    found = subprocess.run(["helm-docs", "--version"], check=True,
                           capture_output=True, text=True).stdout.strip()
    if not found.endswith(f" {HELM_DOCS_VERSION}"):
        print(f"error: helm-docs {HELM_DOCS_VERSION} is needed; found: {found}",
              file=sys.stderr)
        sys.exit(2)

    if not check:
        _helm_docs(REPO_ROOT / "charts", DOC_CHARTS)
        print("\n✓ chart READMEs written")
        return

    stale = []
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        copies = []
        for chart in DOC_CHARTS:
            copy = root / chart.name
            shutil.copytree(chart, copy)
            copies.append(copy)
        _helm_docs(root, copies)
        for chart, copy in zip(DOC_CHARTS, copies):
            want = (copy / "README.md").read_text()
            have = (chart / "README.md").read_text()
            if want != have:
                stale.append(chart / "README.md")
    if stale:
        for path in stale:
            print(f"error: {path.relative_to(REPO_ROOT)} differs from what "
                  "helm-docs writes", file=sys.stderr)
        print("hint: run `angreal helm docs` and commit the READMEs", file=sys.stderr)
        sys.exit(1)
    print("\n✓ chart READMEs match values.yaml and README.md.gotmpl")
