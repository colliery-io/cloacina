#!/usr/bin/env bash
# CLOACINA-T-1374: the tags of the prebuilt CI images.
#
# A tag is the hash of the inputs of its image. The same inputs give the same
# tag in each run, so a run uses an image that a different run built. A
# change to an input gives a new tag, and the run that has it builds the
# image one time. See docs/src/content/docs/contributing/ci.md.
#
# Usage, from the root of the checkout:
#   ci/images/tags.sh                      one line for each image: <name> <reference>
#   ci/images/tags.sh <name>               the reference of one image
#   ci/images/tags.sh --dockerfile <name>  the Dockerfile of a `*-deps` image
#
# The images and their inputs:
#   deps          the skeleton of the root workspace (each Cargo.toml, the
#                 Cargo.lock, rust-toolchain.toml), ci/images/deps/ and the
#                 shared scripts of this folder.
#   duckdb        the skeleton of the root workspace, of the DuckDB provider
#                 and of its certify harness, ci/images/duckdb/ and the
#                 shared scripts.
#   aws-emulator  providers/aws-emulator/Dockerfile (the pins are there).
#   server-deps, agent-deps, compiler-deps
#                 the stage `deps` of the Dockerfile of a release image: the
#                 skeleton of the root workspace, that Dockerfile,
#                 ci/images/skeleton.py and ci/images/prune.sh.
#
# To make an image again with no change to an input, change the line
# `epoch` of its build script.
set -euo pipefail

REGISTRY=${CI_IMAGE_REGISTRY:-ghcr.io/colliery-io}
PYTHON=${PYTHON:-python3}
here=ci/images

# The hash of the files named, with their paths.
hash_files() {
  local file
  for file in "$@"; do
    printf '%s\n' "$file"
    sha256sum <"$file"
  done | sha256sum | cut -c1-64
}

shared=("$here/skeleton.py" "$here/prune.sh" "$here/push-data.sh")

# The Dockerfile whose stage `deps` is the image.
dockerfile_of() {
  case "$1" in
    server-deps) echo Dockerfile ;;
    agent-deps) echo docker/Dockerfile.agent ;;
    compiler-deps) echo deploy/docker/compiler.Dockerfile ;;
    *)
      echo "tags.sh: '$1' has no Dockerfile with a stage deps" >&2
      return 1
      ;;
  esac
}

tag_of() {
  local name=$1 parts
  case "$name" in
    deps)
      parts="$("$PYTHON" "$here/skeleton.py" . --hash)"
      parts+=" $(hash_files "${shared[@]}" "$here"/deps/*)"
      ;;
    duckdb)
      parts="$("$PYTHON" "$here/skeleton.py" . --hash \
        --extra providers/cloacina-provider-duckdb \
        --extra providers/cloacina-provider-duckdb/certify \
        --extra providers/cloacina-provider-sql-common)"
      parts+=" $(hash_files "${shared[@]}" "$here"/duckdb/*)"
      ;;
    aws-emulator)
      parts="$(hash_files providers/aws-emulator/Dockerfile)"
      ;;
    server-deps | agent-deps | compiler-deps)
      parts="$("$PYTHON" "$here/skeleton.py" . --hash)"
      parts+=" $(hash_files "$here/skeleton.py" "$here/prune.sh" "$(dockerfile_of "$name")")"
      ;;
    *)
      echo "tags.sh: no image named '$name'" >&2
      return 1
      ;;
  esac
  printf '%s' "$parts" | sha256sum | cut -c1-16
}

names=(deps duckdb aws-emulator server-deps agent-deps compiler-deps)
if [ "${1:-}" = --dockerfile ]; then
  dockerfile_of "${2:?name}"
elif [ $# -gt 0 ]; then
  echo "${REGISTRY}/cloacina-ci-$1:$(tag_of "$1")"
else
  for name in "${names[@]}"; do
    echo "$name ${REGISTRY}/cloacina-ci-${name}:$(tag_of "$name")"
  done
fi
