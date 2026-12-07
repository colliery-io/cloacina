#!/usr/bin/env bash
# CLOACINA-T-1374: which prebuilt CI images are in the registry. The job
# `Detect Changes` of ci.yml runs it; .github/scripts/ci-plan.sh then decides
# which image the run builds.
#
# Input (environment):
#   GH_TOKEN, GITHUB_ACTOR  for the login to ghcr.io. With no login only a
#                           public image is found.
# Output ($GITHUB_OUTPUT): `missing`, a JSON list of the names of the images
# that the registry does not have (or that this run cannot read).
set -euo pipefail

GITHUB_OUTPUT=${GITHUB_OUTPUT:-/dev/null}

if [ -n "${GH_TOKEN:-}" ]; then
  echo "$GH_TOKEN" | docker login ghcr.io -u "${GITHUB_ACTOR:-ci}" --password-stdin >/dev/null 2>&1 \
    || echo "no login to ghcr.io: only a public image can be read"
fi

missing=()
while read -r name reference; do
  if docker manifest inspect "$reference" >/dev/null 2>&1; then
    printf '%-14s %s  in the registry\n' "$name" "$reference"
  else
    printf '%-14s %s  MISSING\n' "$name" "$reference"
    missing+=("$name")
  fi
done < <(bash ci/images/tags.sh)

list=$(jq -cn '$ARGS.positional' --args "${missing[@]}")
echo "missing=${list}" >>"$GITHUB_OUTPUT"
echo "missing: ${list}"
