#!/usr/bin/env bash
# CLOACINA-T-1749: run a build command in the manylinux_2_28 image.
#
#     bash .github/scripts/build-on-old-glibc.sh cargo build --release ...
#
# A Linux program needs the glibc of the machine that built it, or a newer
# one. The image has glibc 2.28, so the file starts on each system since
# RHEL 8, Debian 10 and Ubuntu 20.04. release-artifacts.yml uses this script
# for the files of a release.
# scripts/check_linked_libraries.py has the same limit and checks the files.
#
# The image has no Rust: it uses the toolchain of the runner. perl-core has
# the Perl modules that the build of OpenSSL needs.
#
# CLOACINA-T-1762: rust-toolchain.toml also names clippy, rustfmt and the WASM
# targets. The runner does not install them, and a release build needs none.
# RUSTUP_TOOLCHAIN gives rustup the version and not that list. With
# RUSTUP_AUTO_INSTALL=0, a version that the runner did not install is an error.
set -euo pipefail

toolchain=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
if [ -z "$toolchain" ]; then
  echo "rust-toolchain.toml has no channel" >&2
  exit 1
fi

status=0
docker run --rm \
  -v "$PWD:$PWD" -w "$PWD" \
  -v "${CARGO_HOME:-$HOME/.cargo}:/cargo" -e CARGO_HOME=/cargo \
  -v "${RUSTUP_HOME:-$HOME/.rustup}:/rustup" -e RUSTUP_HOME=/rustup \
  -e "RUSTUP_TOOLCHAIN=$toolchain" -e RUSTUP_AUTO_INSTALL=0 \
  -e CARGO_NET_RETRY -e OPENSSL_CONFIG_DIR \
  "quay.io/pypa/manylinux_2_28_$(uname -m)" \
  bash -c '
    set -euo pipefail
    export PATH="/cargo/bin:/opt/python/cp312-cp312/bin:$PATH"
    dnf install -y -q perl-core
    pip install -q maturin
    "$@"
  ' bash "$@" || status=$?

# The container runs as root. The next steps of the job change the files.
sudo chown -R "$(id -u):$(id -g)" target
exit "$status"
