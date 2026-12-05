#!/usr/bin/env bash
# CLOACINA-T-1374: builds the content of the image `cloacina-ci-deps`: the
# third-party crates of the root workspace, compiled for the debug builds of
# the CI jobs.
#
# epoch: 2
#
# The job `CI images (deps)` runs it on a runner, in the skeleton of the
# workspace (ci/images/skeleton.py), at the path of a checkout. It is not a
# step of a Dockerfile: a build script of a dependency records the Python
# and the system libraries that it found, and the jobs that use the image
# run on a runner, not in a container.
#
# Each command is the build of one or more jobs, with the same packages and
# features: cargo chooses the features of a dependency from the packages of
# one command. When you add a job that builds with a new set of packages or
# features, add its command here. A test of a job is `cargo test --no-run`
# here, with no `--lib` and no `--test`: the skeleton has no test files, and
# the dependencies are the same.
set -euo pipefail

group() {
  echo "::group::$*"
  "$@"
  echo "::endgroup::"
}

# The cargo settings of the image; the jobs that use the image get the same
# file (.github/actions/ci-image).
cargo_home=${CARGO_HOME:-$HOME/.cargo}
if [ -e "$cargo_home/config.toml" ]; then
  echo "build.sh: $cargo_home/config.toml is there already" >&2
  exit 1
fi
mkdir -p "$cargo_home"
cp "$(dirname "$0")/cargo-config.toml" "$cargo_home/config.toml"

# Debug Binaries, the e2e jobs that build their own binaries, OpenAPI Spec
# Drift.
for package in cloacina-server cloacina-compiler cloacinactl cloacina-agent; do
  group cargo build -p "$package"
done

# Unit Tests.
group cargo test --no-run -p cloacina-workflow
group cargo test --no-run -p cloacina --features postgres,sqlite,macros
group cargo test --no-run -p cloacinactl --no-default-features --features postgres,sqlite

# Integration Tests (rust) and the Feature Builds: one backend each.
for backend in postgres sqlite; do
  group cargo build -p cloacina --no-default-features --features "${backend},macros"
  group cargo test --no-run -p cloacina --no-default-features --features "${backend},macros"
done
group cargo build -p cloacina-python --no-default-features --features sqlite,macros,extension-module

# Integration Tests (rust, postgres), Server Tests (sqlite feature).
group cargo test --no-run -p cloacina-server
group cargo test --no-run -p cloacina-server --features sqlite

# Compiler Tests.
group cargo test --no-run -p cloacina-compiler --features postgres,sqlite

# Crate Tests.
for crate in cloacina-agent cloacina-python cloacina-macros \
  cloacina-workflow-plugin cloacina-api-types cloacina-testing \
  cloacina-tabular cloacina-client; do
  group cargo test --no-run -p "$crate"
done
group cargo test --no-run -p cloacina-constructor-contract --features http

# The loader tests of the provider jobs and the nightly constructor suite.
group cargo test --no-run -p cloacina --features constructors-wasm

# The job Build Cache of the examples.
group cargo build --features postgres,sqlite,macros
