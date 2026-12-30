"""Tests of the scripts of the CI plan (CLOACINA-T-1627).

    python3 -I scripts/tests/test_ci_plan.py

`.github/scripts/ci-plan.sh` decides the jobs of a CI run,
`.github/scripts/ci-result.sh` is its check `CI result`, and
`.github/scripts/full-ci-label.sh` runs a CI run again when the label
`full-ci` is added. Standard library only, and no network: a `gh` made by
the test is first on PATH. The scripts need `bash` and `jq`.
"""

from __future__ import annotations

import json
import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent.parent.parent / ".github" / "scripts"
PLAN = SCRIPTS / "ci-plan.sh"
RESULT = SCRIPTS / "ci-result.sh"
LABEL = SCRIPTS / "full-ci-label.sh"
WORKFLOWS = SCRIPTS.parent / "workflows"

# `gh api [--paginate] [-X POST] PATH [--jq FILTER]`. A GET prints the file of
# the path in $FAKE_ROOT, with no filter. After a cancel, a path that has a file
# with the suffix `.cancelled` gives that one. Each call is a line of
# $FAKE_ROOT/calls.
FAKE_GH = r"""#!/usr/bin/env bash
method=GET; path=""
shift
while [ $# -gt 0 ]; do
  case "$1" in
    -X) method="$2"; shift 2 ;;
    --jq) shift 2 ;;
    -*) shift ;;
    *) path="$1"; shift ;;
  esac
done
echo "$method $path" >> "$FAKE_ROOT/calls"
if [ "$method" = POST ]; then
  case "$path" in */cancel) touch "$FAKE_ROOT/cancelled" ;; esac
  exit 0
fi
file="$FAKE_ROOT/$(printf '%s' "$path" | sed 's#[?&=/]#_#g')"
if [ -f "$FAKE_ROOT/cancelled" ] && [ -f "$file.cancelled" ]; then file="$file.cancelled"; fi
[ -f "$file" ] || exit 1
cat "$file"
"""


class ScriptCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        fakebin = self.root / "fakebin"
        fakebin.mkdir()
        gh = fakebin / "gh"
        gh.write_text(FAKE_GH)
        gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
        # No variable of the CI run that calls the test reaches the script.
        self.env = {
            "PATH": f"{fakebin}{os.pathsep}{os.environ['PATH']}",
            "FAKE_ROOT": str(self.root),
        }

    def answer(self, path: str, body: object, suffix: str = "") -> None:
        """The JSON that the made `gh` prints for a GET of `path`."""
        name = path
        for char in "?&=/":
            name = name.replace(char, "_")
        (self.root / (name + suffix)).write_text(json.dumps(body))

    def calls(self) -> list[str]:
        log = self.root / "calls"
        return log.read_text().splitlines() if log.exists() else []

    # A change to Rust code, a script and a workflow.
    CHANGED = ("rust", "scripts", "workflows", "charts", "docs", "cli")

    def plan(self, **inputs: str) -> dict[str, str]:
        out = self.root / "output"
        out.write_text("")
        env = {
            **self.env,
            "EVENT": "pull_request",
            "CHANGED": json.dumps(list(self.CHANGED)),
            "CRATES": '["cloacina-client"]',
            "MERGE_QUEUE": "on",
            "GITHUB_OUTPUT": str(out),
            **inputs,
        }
        subprocess.run(["bash", str(PLAN)], env=env, check=True, capture_output=True, text=True)
        return dict(line.split("=", 1) for line in out.read_text().splitlines())


class PlanTests(ScriptCase):
    """The jobs of a run, from the event, the base branch and the labels."""

    def test_a_pull_request_into_main_runs_the_fast_tier_only(self):
        plan = self.plan(BASE_REF="main", EVENT_LABELS="[]")
        for job in ("quick_checks", "helm_lint", "release_gate", "tests", "crate_tests",
                    "compiler_tests", "spec_check", "docs_build"):
            self.assertEqual(plan[job], "true", job)
        for job in ("heavy", "tests_heavy", "helm_e2e", "cli_e2e", "debug_binaries"):
            self.assertEqual(plan[job], "false", job)

    def test_a_pull_request_into_another_branch_runs_few_jobs(self):
        plan = self.plan(BASE_REF="release-0.15", EVENT_LABELS="[]")
        for job in ("quick_checks", "helm_lint", "release_gate", "tests", "crate_tests",
                    "compiler_tests", "spec_check", "heavy", "tests_heavy", "cli_e2e"):
            self.assertEqual(plan[job], "false", job)
        self.assertEqual(plan["docs_build"], "true")

    def test_an_integration_branch_runs_the_release_gate(self):
        """CLOACINA-T-1648: `burn-down-*` and `colliery-i-*` are integration branches."""
        burn_down = self.plan(BASE_REF="burn-down-3", EVENT_LABELS="[]")
        self.assertEqual(burn_down["release_gate"], "true")
        self.assertEqual(burn_down["repo_checks"], "true")
        for job in ("quick_checks", "helm_lint", "tests", "crate_tests", "heavy"):
            self.assertEqual(burn_down[job], "false", job)
        self.assertEqual(self.plan(BASE_REF="colliery-i-0731", EVENT_LABELS="[]"), burn_down)

    def test_a_name_that_is_near_an_integration_branch_runs_no_release_gate(self):
        for base in ("colliery-ideas", "my-burn-down-3", "feature/colliery-i-0731"):
            plan = self.plan(BASE_REF=base, EVENT_LABELS="[]")
            self.assertEqual(plan["release_gate"], "false", base)

    def test_the_label_gives_each_base_branch_the_plan_of_main(self):
        labels = '["bug", "full-ci"]'
        on_main = self.plan(BASE_REF="main", EVENT_LABELS=labels)
        for base in ("colliery-i-0731", "burn-down-3", "release-0.15"):
            self.assertEqual(self.plan(BASE_REF=base, EVENT_LABELS=labels), on_main, base)
        for job in ("heavy", "quick_checks", "helm_lint", "release_gate", "tests",
                    "tests_heavy", "crate_tests", "compiler_tests", "examples", "helm_e2e",
                    "cli_e2e", "debug_binaries"):
            self.assertEqual(on_main[job], "true", job)

    def test_the_outside_address_checks_run_on_a_pull_request_only(self):
        """CLOACINA-T-1687: the merge queue and a push do not open an outside
        address. A pull request that changes a file of the checks does, for
        each base branch."""
        pages = '["address-pages"]'
        for base in ("main", "colliery-i-0735", "release-0.15"):
            plan = self.plan(BASE_REF=base, EVENT_LABELS="[]", CHANGED=pages)
            self.assertEqual(plan["outside_addresses"], "true", base)
            self.assertEqual(plan["repo_checks"], "true", base)
        workflows = self.plan(BASE_REF="main", EVENT_LABELS="[]", CHANGED='["workflows"]')
        self.assertEqual(workflows["outside_addresses"], "true")
        rust = self.plan(BASE_REF="main", EVENT_LABELS="[]", CHANGED='["rust", "docs"]')
        self.assertEqual(rust["outside_addresses"], "false")
        for event, ref in (("merge_group", "refs/heads/gh-readonly-queue/main/pr-1"),
                           ("push", "refs/heads/main")):
            plan = self.plan(EVENT=event, REF=ref, CHANGED='["address-pages", "workflows"]')
            self.assertEqual(plan["outside_addresses"], "false", event)

    def test_a_run_with_the_aws_emulator_builds_the_images_it_uses(self):
        """CLOACINA-T-1719: its job for the standing fixture takes `deps`."""
        missing = {"CAN_PUSH": "true", "IMAGES_MISSING": '["deps", "duckdb", "aws-emulator"]'}
        plan = self.plan(BASE_REF="main", EVENT_LABELS='["full-ci"]', CHANGED='["aws"]',
                         CRATES="[]", **missing)
        self.assertEqual(plan["aws_emulator"], "true")
        self.assertEqual(plan["provider_tests"], "false")
        self.assertEqual(json.loads(plan["images_compiled"]), ["deps"])
        self.assertEqual(plan["image_aws_emulator"], "true")

    def test_the_release_artifacts_are_built_in_the_heavy_tier(self):
        """CLOACINA-T-1602: for a change to what they link."""
        changed = '["release-artifacts"]'
        for base, labels, expected in (("main", '["full-ci"]', "true"), ("main", "[]", "false"),
                                       ("colliery-i-0735", '["full-ci"]', "true")):
            plan = self.plan(BASE_REF=base, EVENT_LABELS=labels, CHANGED=changed)
            self.assertEqual(plan["release_artifacts"], expected, (base, labels))
        self.assertEqual(self.plan(EVENT="merge_group", CHANGED=changed)["release_artifacts"], "true")
        rust = self.plan(BASE_REF="main", EVENT_LABELS='["full-ci"]', CHANGED='["rust"]')
        self.assertEqual(rust["release_artifacts"], "false")

    def test_build_jobs_e2e_gets_the_lint_that_it_waits_for(self):
        """CLOACINA-T-1750: with no lint, GitHub skipped the selected job."""
        plan = self.plan(BASE_REF="main", EVENT_LABELS='["full-ci"]', CHANGED='["build-jobs"]')
        self.assertEqual((plan["build_jobs_e2e"], plan["helm_lint"], plan["repo_checks"]),
                         ("true", "true", "true"))

    def test_a_root_manifest_runs_each_job_that_builds_the_crates(self):
        """CLOACINA-T-1685: in the heavy tier. The fast tier stays as it is."""
        # The filters that a change to the root Cargo.toml matches.
        others = ["rust", "api", "compiler", "release-artifacts"]
        manifest = json.dumps(["root-manifests", *others])
        for run in ({"BASE_REF": "main", "EVENT_LABELS": '["full-ci"]'},
                    {"BASE_REF": "colliery-i-0735", "EVENT_LABELS": '["full-ci"]'},
                    {"EVENT": "merge_group"}):
            plan = self.plan(CHANGED=manifest, **run)
            for job in ("helm_e2e", "build_jobs_e2e", "provider_tests", "http_provider_tests",
                        "fleet_e2e", "cli_e2e", "signing_e2e", "aws_emulator", "images",
                        "tests_heavy", "examples", "release_artifacts", "release_images",
                        # Helm chart e2e and Build Jobs e2e wait for the lint.
                        "debug_binaries", "helm_lint", "repo_checks"):
                self.assertEqual(plan[job], "true", (job, run))
        for run in ({"BASE_REF": "main", "EVENT_LABELS": "[]"},
                    {"EVENT": "push", "REF": "refs/heads/main"}):
            self.assertEqual(self.plan(CHANGED=manifest, **run),
                             self.plan(CHANGED=json.dumps(others), **run), run)

    def test_the_root_manifests_are_one_filter(self):
        ci = (WORKFLOWS / "ci.yml").read_text()
        found = re.search(r"\n            root-manifests:\n((?: {14}- '.*'\n)+)", ci)
        self.assertEqual(re.findall(r"'(.*)'", found[1]),
                         ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"])

    def test_another_label_changes_nothing(self):
        self.assertEqual(
            self.plan(BASE_REF="colliery-i-0731", EVENT_LABELS='["bug"]'),
            self.plan(BASE_REF="colliery-i-0731", EVENT_LABELS="[]"),
        )

    def test_the_label_is_read_from_the_api_and_not_from_the_event(self):
        """A run that starts again has the labels of its first start in the event."""
        self.answer("repos/example/cloacina/issues/7/labels", ["full-ci"])
        # The made `gh` applies no filter: the answer is the list of names.
        plan = self.plan(BASE_REF="colliery-i-0731", EVENT_LABELS="[]", PR_NUMBER="7",
                         GITHUB_REPOSITORY="example/cloacina")
        self.assertEqual(plan["heavy"], "true")
        self.assertEqual(plan["quick_checks"], "true")

    def test_the_merge_queue_and_a_push_do_not_read_the_label(self):
        queue = self.plan(EVENT="merge_group", EVENT_LABELS="null")
        self.assertEqual((queue["heavy"], queue["quick_checks"], queue["tests_heavy"]),
                         ("true", "true", "true"))
        push = self.plan(EVENT="push", REF="refs/heads/main", EVENT_LABELS="null")
        self.assertEqual((push["heavy"], push["quick_checks"], push["tests_heavy"]),
                         ("false", "true", "false"))


class ResultTests(ScriptCase):
    """The check `CI result` (CLOACINA-T-1750), with the jobs that ci.yml
    gives it and a plan that ci-plan.sh made."""

    def result(self, **results: str) -> subprocess.CompletedProcess:
        """Each job passed, but for `results`. The plan is the fast tier of a
        pull request into main: it selects no job of the heavy tier."""
        jobs = re.search(r"\n  ci-result:\n    name: .*\n    needs:\n((?:      - .*\n)+)",
                         (WORKFLOWS / "ci.yml").read_text())
        needs = {job: {"result": results.pop(job.replace("-", "_"), "success"), "outputs": {}}
                 for job in re.findall(r"- (\S+)", jobs[1])}
        self.assertEqual(results, {}, "ci.yml has no such job")
        needs["changes"]["outputs"] = self.plan(BASE_REF="main", EVENT_LABELS="[]")
        return subprocess.run(["bash", str(RESULT)], check=False, capture_output=True, text=True,
                              env={**self.env, "NEEDS": json.dumps(needs)})

    def test_each_job_with_success_passes(self):
        """It also shows that the plan has an output for each job."""
        result = self.result()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_job_that_the_plan_did_not_select_can_be_skipped(self):
        result = self.result(images="skipped", release_artifacts="skipped",
                             cloacina_tests_heavy="skipped", helm_chart_e2e="skipped")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_selected_job_that_is_skipped_fails(self):
        result = self.result(quick_checks="skipped", cloacina_tests="skipped")
        self.assertEqual(result.returncode, 1)
        for job in ("quick-checks", "cloacina-tests"):
            self.assertIn(f"::error::{job}: skipped, but the plan selected it", result.stdout)

    def test_each_other_result_fails(self):
        for value in ("abandoned", "cancelled", "failure", "timed_out", ""):
            result = self.result(release_artifacts=value)
            self.assertEqual(result.returncode, 1, value)
            self.assertIn(f"::error::release-artifacts: {value}", result.stdout)

    def test_a_run_with_no_plan_fails(self):
        for value in ("abandoned", "skipped", "failure"):
            self.assertEqual(self.result(changes=value).returncode, 1, value)

    def test_each_job_of_the_release_needs_success(self):
        """`prune-tag-caches` runs after a failure too: it publishes nothing."""
        release = (WORKFLOWS / "unified_release.yml").read_text()
        jobs = {}
        for part in re.split(r"(?m)^(?=  [a-z0-9-]+:\n    name: )", release)[1:]:
            needs = re.search(r"\n    needs: \[(.*)\]", part)
            if needs:
                jobs[part.split(":", 1)[0].strip()] = (
                    needs[1].split(", "), re.search(r"\n    if: (.*)", part)[1])
        del jobs["prune-tag-caches"]
        self.assertIn("publish-pypi", jobs)
        for job, (needs, condition) in jobs.items():
            for need in needs:
                self.assertIn(f"needs.{need}.result == 'success'", condition, job)


class LabelTests(ScriptCase):
    """What the script does with the CI run of the head commit."""

    API = "repos/example/cloacina/actions"
    RUNS = f"{API}/workflows/ci.yml/runs?event=pull_request&head_sha=abc123&per_page=50"
    LABELED = "2026-12-25T10:00:30Z"

    def setUp(self) -> None:
        super().setUp()
        self.env.update({
            "GITHUB_REPOSITORY": "example/cloacina",
            "PR_NUMBER": "7",
            "HEAD_SHA": "abc123",
            "GITHUB_RUN_ID": "900",
            "POLL_SECONDS": "0",
            "POLL_COUNT": "3",
        })
        self.answer(f"{self.API}/runs/900", {"created_at": self.LABELED})
        self.head("abc123")

    def head(self, sha: str, suffix: str = "") -> None:
        """The head commit that the pull request has now."""
        self.answer("repos/example/cloacina/pulls/7", {"head": {"sha": sha}}, suffix)

    def ci_run(self, status: str, planned_at: str | None, pr: int = 7) -> None:
        """One CI run, 41, of the head commit."""
        self.answer(self.RUNS, {"workflow_runs": [
            {"id": 41, "created_at": "2026-12-25T10:00:00Z", "pull_requests": [{"number": pr}]},
        ]})
        self.answer(f"{self.API}/runs/41", {"status": status})
        steps = [{"name": "Run actions/checkout@v4", "started_at": "2026-12-25T10:00:05Z"}]
        if planned_at:
            steps.append({"name": "Plan the jobs", "started_at": planned_at})
        self.answer(f"{self.API}/runs/41/jobs?per_page=100", {"jobs": [
            {"name": "Detect Changes", "steps": steps},
            {"name": "Quick Checks", "steps": []},
        ]})

    def run_script(self) -> subprocess.CompletedProcess:
        return subprocess.run(["bash", str(LABEL)], check=False, env=self.env,
                              capture_output=True, text=True)

    def posts(self) -> list[str]:
        return [call for call in self.calls() if call.startswith("POST")]

    def test_a_run_that_ended_before_the_label_runs_again(self):
        self.ci_run("completed", "2026-12-25T10:00:20.000Z")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [f"POST {self.API}/runs/41/rerun"])

    def test_a_run_that_made_its_plan_after_the_label_is_left(self):
        self.ci_run("in_progress", "2026-12-25T10:00:45Z")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [])

    def test_a_run_with_no_plan_yet_is_left(self):
        self.ci_run("queued", None)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [])

    def test_a_run_in_progress_with_an_old_plan_is_cancelled_and_runs_again(self):
        self.ci_run("in_progress", "2026-12-25T10:00:20Z")
        self.answer(f"{self.API}/runs/41", {"status": "completed"}, suffix=".cancelled")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [f"POST {self.API}/runs/41/cancel",
                                        f"POST {self.API}/runs/41/rerun"])

    def test_a_push_after_the_label_leaves_the_old_head(self):
        """CLOACINA-T-1716: a new run of the old head cancels the run of the push."""
        for status in ("completed", "in_progress"):
            self.ci_run(status, "2026-12-25T10:00:20Z")
            self.head("def456")
            result = self.run_script()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("def456", result.stdout)
            self.assertEqual(self.posts(), [], status)

    def test_a_push_while_the_old_run_stops_leaves_the_old_head(self):
        self.ci_run("in_progress", "2026-12-25T10:00:20Z")
        self.answer(f"{self.API}/runs/41", {"status": "completed"}, suffix=".cancelled")
        self.head("def456", suffix=".cancelled")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [f"POST {self.API}/runs/41/cancel"])

    def test_a_run_that_does_not_stop_fails_and_does_not_run_again(self):
        self.ci_run("in_progress", "2026-12-25T10:00:20Z")
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("did not stop", result.stdout)
        self.assertEqual(self.posts(), [f"POST {self.API}/runs/41/cancel"])

    def test_a_cancelled_run_with_no_plan_runs_again(self):
        self.ci_run("completed", None)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [f"POST {self.API}/runs/41/rerun"])

    def test_no_run_of_the_commit_is_no_failure(self):
        self.answer(self.RUNS, {"workflow_runs": []})
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [])

    def test_the_run_of_another_pull_request_is_not_touched(self):
        self.ci_run("completed", "2026-12-25T10:00:20Z", pr=8)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [])


if __name__ == "__main__":
    unittest.main()
