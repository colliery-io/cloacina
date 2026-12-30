---
title: "Installing `cloacinactl`"
description: "One-line install for the cloacinactl CLI (and bundled daemon subcommand)."
sidebar:
  order: 15
  label: "Installing cloacinactl"
---

`cloacinactl` is the command-line tool of Cloacina. It also contains the daemon (`cloacinactl daemon`).

To embed the engine, you do not need `cloacinactl`. Add the `cloacina` crate, or install the Python package `cloaca` with `pip install cloaca` (see [tutorial 01](../../tutorials/embed/01-first-workflow/)). The Python wheels are for Linux on x86-64 with glibc 2.28 or later and macOS on Apple silicon, CPython 3.9 or later.

The release workflow builds the tarball without the `python` feature. So it needs no Python library, and its daemon runs no packages. The daemon runs Python workflow packages in a build with the feature, which is on by default: `cargo install cloacinactl`. See [Running the Daemon](../embed/running-the-daemon/).

## Prerequisites

The binary of a release needs no other software. The PostgreSQL client library (libpq) and its TLS library (OpenSSL) are in the binary. The same is true for the Python package `cloaca`.

That libpq has these two limits:

- It has no Kerberos (GSSAPI) login and no LDAP lookup of connection parameters. If you need one of them, build from source. The build uses the libpq of your system.
- For `sslrootcert=system`, it reads the certificates of the system from `/etc/ssl`. If your system keeps them in a different folder, set `SSL_CERT_FILE` to the certificate file.

To build from source, or to build a program that has the `cloacina` crate as a dependency, you need:

- Rust 1.100 or later.
- libpq with its development files, for the link step. The default features of the crates include `postgres`, so the build links libpq also when the program uses only SQLite.

| System | Install libpq for a build |
|--------|---------------------------|
| macOS | `brew install libpq`, then `export PQ_LIB_DIR="$(brew --prefix libpq)/lib"` |
| Debian, Ubuntu | `sudo apt-get install libpq-dev` |
| Fedora, RHEL | `sudo dnf install libpq-devel` |

A build of `cloacinactl`, `cloacina-server` or `cloacina-compiler` also links the Python library. Install Python 3.9 or later with its development files (`python3-dev` on Debian and Ubuntu).

To build a `cloacinactl` that has libpq and OpenSSL in it, as a release does, use `cargo install cloacinactl --features bundled-libpq`. This build needs a C compiler, `make` and Perl, and no libpq. Set `OPENSSL_CONFIG_DIR=/etc/ssl` for the build. If you do not, the binary does not find the certificates of the system.

## Install with the script

```sh
curl -fsSL https://raw.githubusercontent.com/colliery-io/cloacina/main/scripts/install.sh | bash
```

The script finds the newest release of `cloacinactl`. It downloads the release archive for your operating system and CPU from [GitHub Releases](https://github.com/colliery-io/cloacina/releases). It checks the SHA-256 checksum of the archive and installs the binary in `~/.cloacina/bin`. If that directory is not on your `PATH`, the script prints the line to add.

The script needs `curl` or `wget`, and `sha256sum` or `shasum`. Give options after `bash -s --`:

| Option | Default | Effect |
|--------|---------|--------|
| `--version vX.Y.Z` | the latest release | Install this release tag. |
| `--prefix DIR` | `$HOME/.cloacina` | Install the binary in `DIR/bin`. If you cannot write to `DIR`, the script uses `sudo`. |
| `--quiet` | off | Write no information messages. |

For example, `curl -fsSL https://raw.githubusercontent.com/colliery-io/cloacina/main/scripts/install.sh | bash -s -- --prefix /usr/local` installs in `/usr/local/bin`. To install from a fork, set `CLOACINA_REPO=owner/repo`.

To upgrade, run the script again. It replaces the binary. To uninstall, delete `cloacinactl` from the `bin` directory, and remove the `PATH` line from your shell configuration.

## Platforms

Each release has binaries for these targets:

- `x86_64-unknown-linux-gnu`
- `aarch64-unknown-linux-gnu`
- `aarch64-apple-darwin`

The Linux binaries and the Python wheel need glibc 2.28 or later. Debian 10, Ubuntu 20.04, RHEL 8 and each later release of these systems have it. To see the version of your system, use `ldd --version`. On a system with an older glibc, or with musl (Alpine Linux), the binary does not start: [build from source](#build-from-source) there.

On other platforms, for example Intel macOS or Windows, the script stops with an error. Build from source there.

## Build from source

```sh
cargo install cloacinactl
```

The crate is on crates.io. The build needs Rust 1.100 or later, libpq and Python: see [Prerequisites](#prerequisites). To build from the repository, use `cargo install --git https://github.com/colliery-io/cloacina cloacinactl`. Add `--tag vX.Y.Z` to build a release.

## Make sure that the install is correct

```sh
cloacinactl --version
cloacinactl daemon --help
```

The version must agree with the release that you installed.

## Container images

Each release publishes three images for `linux/amd64` and `linux/arm64`. Each image has the tags `X.Y.Z`, `X.Y` and `latest`. Use the same version for the three images.

| Image | What it runs |
|-------|--------------|
| `ghcr.io/colliery-io/cloacina-server` | The server, with the web UI |
| `ghcr.io/colliery-io/cloacina-agent` | An agent of the fleet |
| `ghcr.io/colliery-io/cloacina-compiler` | The compiler of uploaded packages |

The agent and compiler images start with the first release after 0.12.0. See [Running the server image](../service/deploying-the-api-server/). To start the images together, see [Run Cloacina with Docker Compose](../service/run-with-docker-compose/).

## The server and compiler binaries

A release has no archive of the `cloacina-server` and `cloacina-compiler` binaries. `cloacinactl server start` and `cloacinactl compiler start` run these binaries from your `PATH`. To get them, build the crates from crates.io with the version of your `cloacinactl`:

```sh
cargo install cloacina-server@X.Y.Z cloacina-compiler@X.Y.Z
```

The build has the same needs as a build of `cloacinactl`: see [Prerequisites](#prerequisites). If you do not want to build, use the container images.

## Helm charts

Each release publishes two charts, with the release version:

| Chart | What it installs |
|-------|------------------|
| `oci://ghcr.io/colliery-io/charts/cloacina-server` | The server, with an optional PostgreSQL and an optional compiler |
| `oci://ghcr.io/colliery-io/charts/cloacina-agent` | A fleet of agents |

The agent chart starts with the first release after 0.12.0. See [Deploying to Kubernetes](../service/deploying-to-kubernetes/).
