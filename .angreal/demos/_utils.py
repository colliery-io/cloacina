"""
Shared utilities for demo commands.
"""

import os
import subprocess

from harness.paths import REPO_ROOT
from harness.postgres import run_database


def run_example(rel_path, name):
    """`cargo run` of the example in the folder `rel_path`. Returns its exit code.

    A tutorial uses SQLite, except 06-multi-tenancy. An example that can use
    Postgres gets a database of its own, because its fallback URL has the
    user-facing port 5432.
    """
    folder = REPO_ROOT / rel_path
    if "tutorial" in rel_path and "06-multi-tenancy" not in rel_path:
        print(f"Running {name} (SQLite-based, no database setup required)")
        return subprocess.run(["cargo", "run"], cwd=folder, check=False).returncode
    with run_database(name, services=()) as database:
        env = {**os.environ, "DATABASE_URL": database.url}
        return subprocess.run(["cargo", "run"], cwd=folder, env=env, check=False).returncode


def get_rust_tutorial_directories():
    """Get all Rust tutorial directories from examples/tutorials/.

    Scans the hierarchical structure:
      tutorials/workflows/library/01-basic-workflow/
      tutorials/workflows/service/07-packaged-workflows/
      tutorials/computation-graphs/library/10-computation-graph/
      tutorials/computation-graphs/service/...

    Returns (dir_name, relative_path) tuples.
    """
    tutorials_dir = REPO_ROOT / "examples" / "tutorials"
    if not tutorials_dir.exists():
        return []
    results = []
    for capability in ["workflows", "computation-graphs"]:
        for mode in ["library", "service"]:
            scan_dir = tutorials_dir / capability / mode
            if scan_dir.exists():
                for d in scan_dir.iterdir():
                    if d.is_dir():
                        rel_path = f"examples/tutorials/{capability}/{mode}/{d.name}"
                        results.append((d.name, rel_path))
    return results


def get_rust_feature_directories():
    """Get all Rust feature example directories from examples/features/.

    Scans the hierarchical structure:
      features/workflows/cron-scheduling/
      features/computation-graphs/packaged-graph/
    """
    features_dir = REPO_ROOT / "examples" / "features"
    if not features_dir.exists():
        return []
    # An example dir is EITHER embedded (has src + Cargo, run via `cargo run` —
    # returned here) OR packaged (has a `package.toml`, run through the server
    # gold path — discovered separately by `get_packaged_example_directories`).
    # `package.toml` presence is the discriminator, so the two registrars never
    # overlap and a packaged example can never be mis-registered as `cargo run`.
    # A couple of embedded dirs are still hand-excluded: python-workflow is a
    # bespoke wheel demo; validation-failures is a negative fixture.
    excluded = {"validation-failures", "python-workflow"}
    results = []
    for capability in ["workflows", "computation-graphs"]:
        scan_dir = features_dir / capability
        if scan_dir.exists():
            for d in scan_dir.iterdir():
                if not d.is_dir() or d.name in excluded:
                    continue
                if (d / "package.toml").exists():
                    continue  # packaged → the gold-path registrar owns it
                rel_path = f"examples/features/{capability}/{d.name}"
                results.append((d.name, rel_path))
    return results


def get_packaged_example_directories():
    """Every packaged example (a dir with a `package.toml`) under
    examples/features/, with its parsed manifest metadata. These run through
    the SERVER gold path (pack → upload → compile → reconcile → execute), so
    the packaged registrar drives them — never `cargo run`.

    Returns (name, rel_path, meta) tuples where meta has `workflow_name` and/or
    `graph_name` (whichever the package declares).
    """
    features_dir = REPO_ROOT / "examples" / "features"
    if not features_dir.exists():
        return []
    results = []
    for capability in ["workflows", "computation-graphs"]:
        scan_dir = features_dir / capability
        if not scan_dir.exists():
            continue
        for d in sorted(scan_dir.iterdir()):
            pt = d / "package.toml"
            if not d.is_dir() or not pt.exists():
                continue
            meta = {}
            for line in pt.read_text().splitlines():
                line = line.strip()
                for key in ("workflow_name", "graph_name"):
                    if line.startswith(key) and "=" in line:
                        meta[key] = line.split("=", 1)[1].strip().strip('"')
            results.append((d.name, f"{capability}/{d.name}", meta))
    return results


def get_python_tutorial_files():
    """Get all Python tutorial files from examples/tutorials/python/.

    Scans the hierarchical structure:
      tutorials/python/workflows/01_first_workflow.py
      tutorials/python/computation-graphs/...
    """
    results = []
    python_dir = REPO_ROOT / "examples" / "tutorials" / "python"
    for capability in ["workflows", "computation-graphs"]:
        scan_dir = python_dir / capability
        if scan_dir.exists():
            for f in scan_dir.iterdir():
                if f.is_file() and f.suffix == ".py" and not f.name.startswith("_"):
                    rel_path = f"examples/tutorials/python/{capability}/{f.name}"
                    results.append((f.name, rel_path))
    return results
