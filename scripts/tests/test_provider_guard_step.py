"""The provider guard step of `ci.yml`, run on real git clones (CLOACINA-T-1707).

    python3 -I scripts/tests/test_provider_guard_step.py

Standard library and git only, no network. Each test makes a repository with
one provider and a clone like the one of the job (each branch, full history,
HEAD on the merge commit). It then runs the commands of the step as they are
in `ci.yml`. The script `provider_wave.py` is the real one, with a fixed
answer in place of crates.io.
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
STEP = '- name: "Provider guard: version bump + changelog"'
MANIFEST = "providers/cloacina-provider-demo/Cargo.toml"
SOURCE = "providers/cloacina-provider-demo/src/lib.rs"
CHANGELOG = "providers/cloacina-provider-demo/CHANGELOG.md"

# The script that the step calls: the real one, on the test repository.
WRAPPER = f"""\
import sys
from pathlib import Path
sys.path.insert(0, {str(ROOT / "scripts")!r})
import provider_wave as wave
wave.REPO = Path.cwd()
wave.PROVIDERS_DIR = wave.REPO / "providers"
wave.COMPAT = wave.PROVIDERS_DIR / "COMPAT.toml"
wave.crates_io_version = lambda name: "0.1.0"
sys.exit(wave.main(sys.argv[1:]))
"""


def step_commands() -> str:
    """The `run: |` block of the provider guard step of `ci.yml`."""
    lines = (ROOT / ".github/workflows/ci.yml").read_text().splitlines()
    start = next(i for i, line in enumerate(lines) if line.strip() == STEP)
    run = next(i for i in range(start, len(lines)) if lines[i].strip() == "run: |")
    indent = len(lines[run]) - len(lines[run].lstrip())
    block = []
    for line in lines[run + 1:]:
        if line.strip() and len(line) - len(line.lstrip()) <= indent:
            break
        block.append(line)
    return textwrap.dedent("\n".join(block))


def git(folder: Path, *args: str) -> str:
    env = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}
    return subprocess.run(
        ["git", "-c", "user.name=Robin", "-c", "user.email=robin@example.com", *args],
        cwd=folder, env=env, capture_output=True, text=True, check=True).stdout.strip()


class ProviderGuardStep(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.origin = Path(self.tmp.name) / "origin"
        self.origin.mkdir()
        git(self.origin, "init", "-q", "-b", "base")
        self.commit("first", {
            MANIFEST: '[package]\nname = "cloacina-provider-demo"\nversion = "0.1.0"\n',
            SOURCE: "// one\n",
            "scripts/provider_wave.py": WRAPPER,
        })

    def commit(self, message: str, files: dict) -> str:
        for name, text in files.items():
            path = self.origin / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        git(self.origin, "add", "-A")
        git(self.origin, "commit", "-q", "-m", message)
        return git(self.origin, "rev-parse", "HEAD")

    def checkout(self, files: dict) -> Path:
        """A pull request with `files`, and the clone that its job works in."""
        git(self.origin, "checkout", "-q", "-b", "change")
        self.commit("the change", files)
        git(self.origin, "checkout", "-q", "-b", "merged", "base")
        git(self.origin, "merge", "-q", "--no-ff", "-m", "merge", "change")
        clone = Path(self.tmp.name) / "clone"
        git(self.origin, "clone", "-q", self.origin.as_uri(), str(clone))
        git(clone, "checkout", "-q", "--detach", "origin/merged")
        git(self.origin, "checkout", "-q", "base")
        return clone

    def move_base(self):
        """Other pull requests land in the base, one with a provider change."""
        self.commit("other", {"other.txt": "other\n"})
        self.commit("other provider", {SOURCE: "// from a different pull request\n"})

    def run_step(self, clone: Path, base_ref: str = "", queue_base: str = ""):
        return subprocess.run(
            ["bash", "-c", step_commands()], cwd=clone, capture_output=True, text=True,
            env={**os.environ, "BASE_REF": base_ref, "QUEUE_BASE_SHA": queue_base})

    def test_base_that_moved_after_the_checkout_does_not_fail_the_guard(self):
        clone = self.checkout({"docs.md": "text\n"})
        self.move_base()
        done = self.run_step(clone, base_ref="base")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("no provider source changes", done.stdout)

    def test_provider_change_with_no_bump_fails_when_the_base_moved(self):
        clone = self.checkout({SOURCE: "// two\n"})
        self.move_base()
        done = self.run_step(clone, base_ref="base")
        self.assertEqual(done.returncode, 1)
        self.assertIn("src changed but version 0.1.0 == published", done.stderr)

    def test_bump_with_no_changelog_fails(self):
        manifest = '[package]\nname = "cloacina-provider-demo"\nversion = "0.2.0"\n'
        done = self.run_step(self.checkout({MANIFEST: manifest}), base_ref="base")
        self.assertEqual(done.returncode, 1)
        self.assertIn("no CHANGELOG entry for [0.2.0]", done.stderr)

    def test_bump_with_changelog_passes(self):
        manifest = '[package]\nname = "cloacina-provider-demo"\nversion = "0.2.0"\n'
        clone = self.checkout({MANIFEST: manifest, CHANGELOG: "## [0.2.0]\n"})
        done = self.run_step(clone, base_ref="base")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("with changelog entry", done.stdout)

    def test_merge_queue_compares_with_the_parent_of_the_group(self):
        base = git(self.origin, "rev-parse", "base")
        done = self.run_step(self.checkout({"docs.md": "text\n"}), queue_base=base)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("no provider source changes", done.stdout)

    def test_merge_queue_provider_change_with_no_bump_fails(self):
        base = git(self.origin, "rev-parse", "base")
        done = self.run_step(self.checkout({SOURCE: "// two\n"}), queue_base=base)
        self.assertEqual(done.returncode, 1)
        self.assertIn("src changed but version 0.1.0 == published", done.stderr)

    def test_no_merge_base_fails_and_names_the_cause(self):
        clone = self.checkout({"docs.md": "text\n"})
        self.move_base()
        git(clone, "fetch", "-q", "--depth=1", "origin", "base")
        done = self.run_step(clone, base_ref="base")
        self.assertEqual(done.returncode, 1)
        self.assertIn("cannot compare HEAD with origin/base", done.stderr)
        self.assertNotIn("Traceback", done.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
