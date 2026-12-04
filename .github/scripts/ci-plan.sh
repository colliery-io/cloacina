#!/usr/bin/env bash
# CLOACINA-T-1373: the plan of one CI run. The `Detect Changes` job of
# .github/workflows/ci.yml runs it; each other job reads one output.
#
# Input (environment):
#   EVENT         github.event_name: pull_request, merge_group or push
#   BASE_REF      github.base_ref (the base branch of a pull request)
#   REF           github.ref
#   PR_NUMBER     the number of the pull request, or empty
#   EVENT_LABELS  a JSON list of the label names in the event, or null
#   MERGE_QUEUE   the repository variable MERGE_QUEUE
#   CHANGED       a JSON list of the path filters that matched
#   CRATES        a JSON list of the crates whose tests run
#
# Output ($GITHUB_OUTPUT): `heavy`, and one `true` or `false` per job.
#
# The two tiers:
#   fast   runs on each push to a pull request.
#   heavy  runs in the merge queue, on a pull request with the label
#          `full-ci`, and everywhere while MERGE_QUEUE is not `on`.
set -euo pipefail

: "${EVENT:?}" "${CHANGED:?}"
BASE_REF=${BASE_REF:-}
REF=${REF:-}
PR_NUMBER=${PR_NUMBER:-}
EVENT_LABELS=${EVENT_LABELS:-null}
MERGE_QUEUE=${MERGE_QUEUE:-}
CRATES=${CRATES:-[]}
GITHUB_OUTPUT=${GITHUB_OUTPUT:-/dev/null}

# True when one of the named path filters matched.
any() {
  local filter
  for filter in "$@"; do
    if jq -e --arg f "$filter" 'index($f) != null' <<<"$CHANGED" >/dev/null; then
      return 0
    fi
  done
  return 1
}

# --- the event ---------------------------------------------------------------
is_pr=false
in_queue=false
on_push=false
case "$EVENT" in
  pull_request) is_pr=true ;;
  merge_group) in_queue=true ;;
  push) on_push=true ;;
esac

pr_or_queue=false
if $is_pr || $in_queue; then pr_or_queue=true; fi

# The jobs that ci.yml always had run for a base of main or develop. The
# merge queue and a push are on those branches.
main_base=true
if $is_pr; then
  case "$BASE_REF" in
    main | develop) ;;
    *) main_base=false ;;
  esac
fi

# The release gate: a pull request to main or to an integration branch, and
# the merge queue.
gate_base=$in_queue
if $is_pr; then
  case "$BASE_REF" in
    main | burn-down-*) gate_base=true ;;
  esac
fi

push_main=false
if $on_push && [ "$REF" = refs/heads/main ]; then push_main=true; fi

# --- the heavy tier (the one place that decides it) --------------------------
# The labels come from the API, so a new run of the same event sees a label
# that was added after the push. The event's own list is the fallback.
labels=$EVENT_LABELS
if $is_pr && [ -n "$PR_NUMBER" ] && [ -n "${GITHUB_REPOSITORY:-}" ]; then
  if live=$(gh api "repos/${GITHUB_REPOSITORY}/issues/${PR_NUMBER}/labels" --jq '[.[].name]' 2>/dev/null); then
    labels=$live
  else
    echo "::warning::could not read the labels from the API; the labels of the event are used"
  fi
fi
full_ci=false
if $is_pr && jq -e '(. // []) | index("full-ci") != null' <<<"$labels" >/dev/null; then
  full_ci=true
fi

heavy=false
if $in_queue || $full_ci || [ "$MERGE_QUEUE" != on ]; then heavy=true; fi

# --- one line per job ---------------------------------------------------------
emit() {
  echo "$1=$2" >>"$GITHUB_OUTPUT"
  printf '%-20s %s\n' "$1" "$2"
}
# yes_if <command...>: prints `true` when the command succeeds, else `false`.
yes_if() { if "$@"; then echo true; else echo false; fi; }
all() {
  local condition
  for condition in "$@"; do
    if ! $condition; then return 1; fi
  done
  return 0
}

echo "event=$EVENT base=$BASE_REF MERGE_QUEUE=${MERGE_QUEUE:-<not set>} full-ci label=$full_ci"
echo "filters that matched: $CHANGED"
echo
emit heavy "$heavy"

# Fast tier.
rust_lanes=$(yes_if any rust harness workflows)
quick_checks=$(yes_if any rust api workflows harness scripts)
helm_lint=$(yes_if any charts harness workflows)
provider_guard=$(yes_if any provider-any)
spec_check=$(yes_if any api flags workflows)
ui_checks=$(yes_if any ui api workflows)
compiler_tests=$(yes_if any compiler workflows)
if $on_push; then compiler_tests=true; fi
crate_tests=false
if [ "$(jq 'length' <<<"$CRATES")" -gt 0 ]; then crate_tests=true; fi
docs_from_code=$(yes_if any rust harness workflows examples)
docs_from_docs=$(yes_if any docs)

quick_checks=$(yes_if all $main_base "$quick_checks")
helm_lint=$(yes_if all $main_base "$helm_lint")
release_gate=$gate_base
provider_guard=$(yes_if all $pr_or_queue "$provider_guard")
repo_checks=false
if $helm_lint || $release_gate || $provider_guard; then repo_checks=true; fi
tests=$(yes_if all $main_base "$rust_lanes")
docs_build=false
if { $main_base && $docs_from_code; } || { $pr_or_queue && $docs_from_docs; }; then
  docs_build=true
fi

emit quick_checks "$quick_checks"
emit repo_checks "$repo_checks"
emit helm_lint "$helm_lint"
emit release_gate "$release_gate"
emit provider_guard "$provider_guard"
emit spec_check "$(yes_if all $main_base "$spec_check")"
emit ui_checks "$(yes_if all $main_base "$ui_checks")"
emit tests "$tests"
emit compiler_tests "$(yes_if all $main_base "$compiler_tests")"
emit crate_tests "$(yes_if all $main_base $crate_tests)"
emit docs_build "$docs_build"
# CLOACINA-T-1374: the job that saves the shared build caches. Only a run on
# `main` can save a cache that pull requests and the merge queue read.
emit build_caches "$(yes_if all $push_main "$rust_lanes")"

# Heavy tier.
# The duckdb leg runs its S3 tests against the AWS Emulator (CLOACINA-T-1374).
provider_tests=$(yes_if any providers workflows aws-emulator-core)
http_provider_tests=$(yes_if any http-providers workflows)
if $on_push; then
  provider_tests=true
  http_provider_tests=true
fi
aws_event=false
if $pr_or_queue || $push_main; then aws_event=true; fi

tests_heavy=$(yes_if all $heavy "$tests")
examples=$(yes_if all $heavy $main_base "$docs_from_code")
helm_e2e=$(yes_if all $heavy $main_base "$(yes_if any charts workflows)")
fleet_e2e=$(yes_if all $heavy $pr_or_queue "$(yes_if any fleet)")
cli_e2e=$(yes_if all $heavy $pr_or_queue "$(yes_if any cli)")
signing_e2e=$(yes_if all $heavy $pr_or_queue "$(yes_if any signing)")
# CLOACINA-T-1374: one build of the four debug binaries, for the jobs that
# start them. It runs when one of those jobs runs.
debug_binaries=false
if $tests_heavy || $examples || $fleet_e2e || $cli_e2e || $signing_e2e; then
  debug_binaries=true
fi

emit tests_heavy "$tests_heavy"
emit provider_tests "$(yes_if all $heavy $main_base "$provider_tests")"
emit http_provider_tests "$(yes_if all $heavy $main_base "$http_provider_tests")"
emit examples "$examples"
emit helm_e2e "$helm_e2e"
emit fleet_e2e "$fleet_e2e"
emit cli_e2e "$cli_e2e"
emit signing_e2e "$signing_e2e"
emit debug_binaries "$debug_binaries"
emit aws_emulator "$(yes_if all $heavy $aws_event "$(yes_if any aws)")"
emit images "$(yes_if all $heavy $pr_or_queue "$(yes_if any images)")"
