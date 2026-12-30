#!/usr/bin/env bash
# CLOACINA-T-1627: the label `full-ci` on an open pull request starts the full
# plan. The job of .github/workflows/full-ci-label.yml runs this script when
# the label is added.
#
# The plan of a CI run reads the labels from the API when it starts
# (.github/scripts/ci-plan.sh). So this script finds the CI run of the head
# commit and, if that run made its plan before the label, runs it again. It
# starts no second workflow: a pull request keeps one check `CI result`.
#
# A push after the label starts a CI run of its own, which reads the label. A
# new run of the old head cancels that run: the two share a concurrency group.
# So the script reads the head of the pull request just before it cancels a run
# and just before it starts one, and stops when the head is a different commit
# (CLOACINA-T-1716).
#
# Input (environment):
#   GITHUB_REPOSITORY  owner/name
#   PR_NUMBER          the number of the pull request
#   HEAD_SHA           the head commit of the pull request at the label
#   GITHUB_RUN_ID      the id of the run of this script; the time at which
#                      GitHub made it is the time of the label
#   GH_TOKEN           a token with `actions: write` and `pull-requests: read`
#   POLL_SECONDS       the wait between two reads of a run that stops (10)
#   POLL_COUNT         the number of reads (60)
#
# The names `ci.yml`, `Detect Changes` and `Plan the jobs` are the workflow
# file, the job and the step of the plan in .github/workflows/ci.yml.
set -euo pipefail

: "${GITHUB_REPOSITORY:?}" "${PR_NUMBER:?}" "${HEAD_SHA:?}" "${GITHUB_RUN_ID:?}"
POLL_SECONDS=${POLL_SECONDS:-10}
POLL_COUNT=${POLL_COUNT:-60}
api="repos/${GITHUB_REPOSITORY}/actions"

labeled_at=$(gh api "$api/runs/${GITHUB_RUN_ID}" | jq -r '.created_at')

# The newest CI run of the head commit for this pull request. The run of a
# pull request from a fork has an empty `pull_requests` list.
run_id=$(gh api "$api/workflows/ci.yml/runs?event=pull_request&head_sha=${HEAD_SHA}&per_page=50" \
  | jq -r --argjson pr "$PR_NUMBER" '
      [.workflow_runs[]
       | select((.pull_requests | length) == 0 or any(.pull_requests[]; .number == $pr))]
      | sort_by(.created_at) | last | .id // empty')
if [ -z "$run_id" ]; then
  echo "::notice::no CI run of ${HEAD_SHA} was found; the next run reads the label"
  exit 0
fi

# Ends the script when a push came after the label.
stop_if_head_moved() {
  local head
  head=$(gh api "repos/${GITHUB_REPOSITORY}/pulls/${PR_NUMBER}" | jq -r '.head.sha')
  if [ "$head" != "$HEAD_SHA" ]; then
    echo "The head is ${head} and not ${HEAD_SHA}. The run of the push reads the label. Nothing to do."
    exit 0
  fi
}

run_status() { gh api "$api/runs/${run_id}" | jq -r '.status'; }

# `after`, `before` or `none`: the start of the plan step against the label.
# A time that jq cannot read counts as `before`: a second run is safe.
planned=$(gh api --paginate "$api/runs/${run_id}/jobs?per_page=100" \
  | jq -rs --arg labeled "$labeled_at" '
      def seconds: try (sub("\\.[0-9]+"; "") | fromdateiso8601) catch 0;
      [.[].jobs[] | select(.name == "Detect Changes") | .steps[]?
       | select(.name == "Plan the jobs") | .started_at // empty]
      | if length == 0 then "none"
        elif (last | seconds) > ($labeled | seconds) then "after"
        else "before" end')

status=$(run_status)
echo "CI run ${run_id}: status ${status}, plan ${planned} the label (${labeled_at})"

if [ "$planned" = after ]; then
  echo "The run read the label. Nothing to do."
  exit 0
fi
if [ "$planned" = none ] && [ "$status" != completed ]; then
  echo "The run has no plan yet; it reads the label when it makes one. Nothing to do."
  exit 0
fi

stop_if_head_moved
if [ "$status" != completed ]; then
  echo "The run made its plan before the label. Cancel it, then run it again."
  # The run can end between the read and the cancel: then the cancel fails.
  gh api -X POST "$api/runs/${run_id}/cancel" >/dev/null || true
  count=0
  until [ "$(run_status)" = completed ]; do
    count=$((count + 1))
    if [ "$count" -ge "$POLL_COUNT" ]; then
      echo "::error::CI run ${run_id} did not stop; select Re-run all jobs on its page"
      exit 1
    fi
    sleep "$POLL_SECONDS"
  done
  stop_if_head_moved
fi

gh api -X POST "$api/runs/${run_id}/rerun" >/dev/null
echo "CI run ${run_id} runs again, with the label \`full-ci\`."
