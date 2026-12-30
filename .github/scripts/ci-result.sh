#!/usr/bin/env bash
# CLOACINA-T-1750: the check `CI result` of .github/workflows/ci.yml.
#
# Input (environment):
#   NEEDS  the `needs` context of the job, as JSON: for each job its result,
#          and for the job `changes` the plan (the outputs of ci-plan.sh)
#
# The script names the results that pass, not those that fail. GitHub gives a
# called workflow the result `abandoned` when one of its jobs gets no runner.
#   - `success` passes.
#   - `skipped` passes only when the plan did not select the job. A selected
#     job that did not run has shown nothing.
#   - Each other result fails.
#
# The plan has one output for each job: the id of the job with `_` for `-`,
# or the name in the table below. A job with no output in the plan fails.
set -euo pipefail

: "${NEEDS:?}"

jq -r 'to_entries[] | "\(.value.result)\t\(.key)"' <<<"$NEEDS" | sort

bad=$(jq -r '
  {
    "cloacina-tests": "tests",
    "cloacina-tests-heavy": "tests_heavy",
    "examples-docs": "examples",
    "helm-chart-e2e": "helm_e2e"
  } as $names
  | (.changes.outputs // {}) as $plan
  | to_entries[]
  | .key as $job
  | .value.result as $result
  | $plan[$names[$job] // ($job | gsub("-"; "_"))] as $selected
  | if $job == "changes" then select($result != "success") | "\($job): \($result)"
    elif $selected == null then "\($job): the plan has no output for this job"
    elif $result == "success" then empty
    elif $result != "skipped" then "\($job): \($result)"
    elif $selected != "false" then "\($job): skipped, but the plan selected it"
    else empty end' <<<"$NEEDS")

if [ -n "$bad" ]; then
  while IFS= read -r line; do echo "::error::$line"; done <<<"$bad"
  exit 1
fi
echo "Each job that the plan selected passed."
