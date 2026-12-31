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
#   IMAGES_MISSING  a JSON list of the prebuilt CI images that the registry
#                 does not have (ci/images/check.sh)
#   CAN_PUSH      `true` when the run can push an image to the registry
#
# Output ($GITHUB_OUTPUT): `heavy`, and one `true` or `false` per job.
#
# The two tiers:
#   fast   runs on each push to a pull request.
#   heavy  runs in the merge queue, on a pull request with the label
#          `full-ci`, and everywhere while MERGE_QUEUE is not `on`.
#
# The base branch of a pull request also decides: most jobs run only for a
# base of main or develop. The label `full-ci` takes that limit away.
set -euo pipefail

: "${EVENT:?}" "${CHANGED:?}"
BASE_REF=${BASE_REF:-}
REF=${REF:-}
PR_NUMBER=${PR_NUMBER:-}
EVENT_LABELS=${EVENT_LABELS:-null}
MERGE_QUEUE=${MERGE_QUEUE:-}
CRATES=${CRATES:-[]}
IMAGES_MISSING=${IMAGES_MISSING:-[]}
CAN_PUSH=${CAN_PUSH:-false}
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

# --- the label `full-ci` ------------------------------------------------------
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

# --- the base branch -----------------------------------------------------------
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
# the merge queue. An integration branch is `burn-down-*`, or `colliery-i-*`:
# the branch of an initiative (CLOACINA-T-1648).
gate_base=$in_queue
if $is_pr; then
  case "$BASE_REF" in
    main | burn-down-* | colliery-i-*) gate_base=true ;;
  esac
fi

# CLOACINA-T-1627: with the label `full-ci`, a pull request has the plan of a
# pull request into main, for each base branch. A task pull request into an
# integration branch gets its checks this way, before the branch goes to main.
if $full_ci; then
  main_base=true
  gate_base=true
fi

push_main=false
if $on_push && [ "$REF" = refs/heads/main ]; then push_main=true; fi

# --- the heavy tier (the one place that decides it) --------------------------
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
quick_checks=$(yes_if any rust api workflows harness scripts source-checks)
# `build-jobs`: Build Jobs e2e starts only after the lint (CLOACINA-T-1750).
helm_lint=$(yes_if any charts harness workflows build-jobs)
# CLOACINA-T-1685: a root manifest runs Helm chart e2e and Build Jobs e2e in
# the heavy tier, and the two start only after the lint.
if $heavy && any root-manifests; then helm_lint=true; fi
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
# CLOACINA-T-1687: the checks that open an outside address (the install
# address, the chart and Python package links). On a pull request that
# changes a file they read, for each base branch. Not in the merge queue and
# not on a push: there a fault of the other side fails a run that the change
# did not cause. The nightly run and a release run them too (nightly.yml).
outside_addresses=$(yes_if all $is_pr "$(yes_if any address-pages workflows)")
repo_checks=false
if $helm_lint || $release_gate || $provider_guard || $outside_addresses; then
  repo_checks=true
fi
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
emit outside_addresses "$outside_addresses"
spec_check=$(yes_if all $main_base "$spec_check")
compiler_tests=$(yes_if all $main_base "$compiler_tests")
crate_tests=$(yes_if all $main_base $crate_tests)
emit spec_check "$spec_check"
emit ui_checks "$(yes_if all $main_base "$ui_checks")"
emit tests "$tests"
emit compiler_tests "$compiler_tests"
emit crate_tests "$crate_tests"
emit docs_build "$docs_build"
# CLOACINA-T-1374: the job that saves the build cache of the cloaca wheel.
# Only a run on `main` can save a cache that pull requests and the merge
# queue read.
emit build_caches "$(yes_if all $push_main "$rust_lanes")"

# Heavy tier. A change to a root manifest (`root-manifests`) runs each job that
# builds the crates of the workspace (CLOACINA-T-1685).
# The duckdb leg runs its S3 tests against the AWS Emulator (CLOACINA-T-1374).
provider_tests=$(yes_if any providers workflows aws-emulator-core root-manifests)
http_provider_tests=$(yes_if any http-providers workflows root-manifests)
if $on_push; then
  provider_tests=true
  http_provider_tests=true
fi
aws_event=false
if $pr_or_queue || $push_main; then aws_event=true; fi

tests_heavy=$(yes_if all $heavy "$tests")
examples=$(yes_if all $heavy $main_base "$docs_from_code")
helm_e2e=$(yes_if all $heavy $main_base "$(yes_if any charts workflows root-manifests)")
# CLOACINA-T-1412: package builds as Kubernetes Jobs.
build_jobs_e2e=$(yes_if all $heavy $main_base "$(yes_if any build-jobs charts workflows root-manifests)")
fleet_e2e=$(yes_if all $heavy $pr_or_queue "$(yes_if any fleet root-manifests)")
cli_e2e=$(yes_if all $heavy $pr_or_queue "$(yes_if any cli root-manifests)")
signing_e2e=$(yes_if all $heavy $pr_or_queue "$(yes_if any signing root-manifests)")
# CLOACINA-T-1374: one build of the four debug binaries, for the jobs that
# start them. It runs when one of those jobs runs.
debug_binaries=false
if $tests_heavy || $examples || $fleet_e2e || $cli_e2e || $signing_e2e \
  || $helm_e2e || $build_jobs_e2e; then
  debug_binaries=true
fi

provider_tests=$(yes_if all $heavy $main_base "$provider_tests")
http_provider_tests=$(yes_if all $heavy $main_base "$http_provider_tests")
aws_emulator=$(yes_if all $heavy $aws_event "$(yes_if any aws root-manifests)")
images=$(yes_if all $heavy $pr_or_queue "$(yes_if any images root-manifests)")
# CLOACINA-T-1602: the wheels and the cloacinactl archives of a release.
release_artifacts=$(yes_if all $heavy $pr_or_queue "$(yes_if any release-artifacts)")
# CLOACINA-T-1673: one build of the release images, for the jobs that load
# them.
release_images=false
if $helm_e2e || $build_jobs_e2e || $images; then release_images=true; fi
emit tests_heavy "$tests_heavy"
emit provider_tests "$provider_tests"
emit http_provider_tests "$http_provider_tests"
emit examples "$examples"
emit helm_e2e "$helm_e2e"
emit build_jobs_e2e "$build_jobs_e2e"
emit fleet_e2e "$fleet_e2e"
emit cli_e2e "$cli_e2e"
emit signing_e2e "$signing_e2e"
emit debug_binaries "$debug_binaries"
emit aws_emulator "$aws_emulator"
emit images "$images"
emit release_artifacts "$release_artifacts"
emit release_images "$release_images"

# --- the prebuilt CI images (CLOACINA-T-1374) ---------------------------------
# The run builds an image when three things are true: a job of the run uses
# it, the registry does not have its tag, and the run can push (not a pull
# request from a fork). A job that finds no image builds all by itself.
missing() { jq -e --arg n "$1" 'index($n) != null' <<<"$IMAGES_MISSING" >/dev/null; }
uses_deps=false
if $tests_heavy || $compiler_tests || $crate_tests || $spec_check \
  || $examples || $debug_binaries || $provider_tests || $http_provider_tests \
  || $aws_emulator; then
  uses_deps=true
fi
uses_duckdb=$provider_tests
uses_aws_emulator=false
if $aws_emulator || $provider_tests; then uses_aws_emulator=true; fi

# The dependency layers of the three release images.

image_deps=$(yes_if all "$CAN_PUSH" $uses_deps "missing deps")
image_duckdb=$(yes_if all "$CAN_PUSH" "$uses_duckdb" "missing duckdb")
image_aws_emulator=$(yes_if all "$CAN_PUSH" $uses_aws_emulator "missing aws-emulator")
release=()
for image in server-deps agent-deps compiler-deps; do
  if [ "$CAN_PUSH" = true ] && $release_images && missing "$image"; then
    release+=("$image")
  fi
done
ci_images=false
if $image_deps || $image_duckdb || $image_aws_emulator || [ "${#release[@]}" -gt 0 ]; then
  ci_images=true
fi
echo
echo "images that the registry does not have: $IMAGES_MISSING; this run can push: $CAN_PUSH"
# `images_compiled` is the matrix of the job that builds `deps` and `duckdb`.
compiled=()
if $image_deps; then compiled+=(deps); fi
if $image_duckdb; then compiled+=(duckdb); fi
emit ci_images "$ci_images"
emit images_compiled "$(jq -cn '$ARGS.positional' --args "${compiled[@]}")"
# `images_release` is the matrix of the job that builds the dependency layers.
emit images_release "$(jq -cn '$ARGS.positional' --args "${release[@]}")"
emit image_aws_emulator "$image_aws_emulator"
