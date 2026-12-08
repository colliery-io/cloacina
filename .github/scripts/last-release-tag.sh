#!/usr/bin/env bash
# The last release before the version under test (CLOACINA-T-1368): the newest
# tag vX.Y.Z whose version is below the version of the root Cargo.toml. On a
# release run the tag of the release itself is the newest tag; it is not the
# previous release.
#
# Usage: last-release-tag.sh [REPO_DIR]   (prints the tag, or nothing)
set -euo pipefail
dir=${1:-.}
head_ver=$(sed -n 's/^version = "\([0-9][0-9.]*\)"$/\1/p' "$dir/Cargo.toml" | head -n1)
[ -n "$head_ver" ] || { echo "no version in $dir/Cargo.toml" >&2; exit 1; }
git -C "$dir" tag --list 'v*' --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' |
while read -r tag; do
  ver=${tag#v}
  [ "$ver" = "$head_ver" ] && continue
  lower=$(printf '%s\n%s\n' "$ver" "$head_ver" | sort -V | head -n1)
  if [ "$lower" = "$ver" ]; then
    echo "$tag"
    break
  fi
done
