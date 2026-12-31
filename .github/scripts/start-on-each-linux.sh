#!/usr/bin/env bash
# CLOACINA-T-1749: start one release file on the Linux systems with the
# oldest glibc that are in wide use. No container has a libpq.
#
#     bash .github/scripts/start-on-each-linux.sh dist/cloacinactl-*.tar.gz
set -euo pipefail

artifact=${1:?}

# start <system> <image> <command that installs Python>
start() {
  echo "== $1"
  docker run --rm -v "$PWD:/src:ro" -w /src "$2" \
    sh -c "$3 && python3 scripts/check_linked_libraries.py --start \"\$1\"" sh "$artifact"
}

start "Debian 12" python:3.12-slim-bookworm true
start "Ubuntu 22.04" ubuntu:22.04 \
  "apt-get -o Acquire::Retries=5 -qq update && apt-get -o Acquire::Retries=5 -qq install -y python3-venv >/dev/null"
start "RHEL 9" registry.access.redhat.com/ubi9/ubi true
