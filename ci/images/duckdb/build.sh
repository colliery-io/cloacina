#!/usr/bin/env bash
# CLOACINA-T-1374: builds the content of the image `cloacina-ci-duckdb`: the
# third-party crates of the DuckDB provider and of its certify harness. The
# crate `libduckdb-sys` is one of them: with the feature `bundled` its build
# script compiles DuckDB from the C++ source in the crate (10 minutes for
# each build). The image holds the result, so the job `Provider Tests
# (cloacina-provider-duckdb)` compiles the provider and not DuckDB.
#
# epoch: 3
#
# The job `CI images (duckdb)` runs it on a runner, in the skeleton of the
# workspace and of the provider (ci/images/skeleton.py), at the path of a
# checkout. The commands are the commands of the job, in the same folders
# and with the same variables.
set -euo pipefail

root=$PWD
group() {
  echo "::group::$*"
  "$@"
  echo "::endgroup::"
}

cd "$root/providers/cloacina-provider-duckdb"
# The step `fmt, clippy and tests of the provider` sets this variable (see
# ci.yml). With it, clippy and the tests use one build of DuckDB.
export CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG=true
group cargo clippy --all-targets
group cargo test --no-run
unset CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG

# The step `Certify harness`: the harness builds in the root `target`
# folder, and it packages the provider there with a release build.
#
# The harness starts that release build itself, as a child of `cargo run`.
# The child gets the variables that cargo gives a program it runs
# (CARGO_PKG_NAME, CARGO_MANIFEST_DIR, OUT_DIR and others), and the build
# script of the crate `ring` records them. A release build from this shell
# has other values: the job then compiled `ring` again, and DuckDB after it
# (11 minutes, and 13 minutes more for the manifest program). So here the source file of the harness is a program that
# starts the same command, and `cargo run` runs it.
export CARGO_TARGET_DIR="$root/target"
cd "$root/providers/cloacina-provider-duckdb/certify"
cat > src/main.rs <<'RUST'
// The two cargo commands of the package step of cloacina
// (crates/cloacina/src/packaging/constructor_provider.rs): the release build
// of the library, and the debug run of the program that prints the manifest.
// The second one compiles DuckDB in debug mode in the root `target` folder.
fn main() {
    let provider = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    for args in [
        &["build", "--lib", "--features", "native", "--release"][..],
        &["run", "--quiet", "--bin", "emit_manifest", "--features", "native"][..],
    ] {
        let status = std::process::Command::new("cargo")
            .args(args)
            .current_dir(provider)
            .status()
            .expect("cargo");
        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }
    }
}
RUST
group cargo run
