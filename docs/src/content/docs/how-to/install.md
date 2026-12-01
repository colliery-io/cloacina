---
title: "Installing `cloacinactl`"
description: "One-line install for the cloacinactl CLI (and bundled daemon subcommand)."
sidebar:
  order: 15
  label: "Installing cloacinactl"
---

`cloacinactl` is the command-line tool of Cloacina. It also contains the daemon (`cloacinactl daemon`).

To embed the engine, you do not need `cloacinactl`. Add the `cloacina` crate, or install the Python package `cloaca` with `pip install cloaca` (see [tutorial 01](../../tutorials/embed/01-first-workflow/)). The Python wheels are for Linux on x86-64 and macOS on Apple silicon, CPython 3.9 or later.

The release workflow builds the tarball without the `python` feature. So it needs no Python library, and its daemon runs no packages. The daemon runs Python workflow packages in a build with the feature, which is on by default: `cargo install cloacinactl`. See [Running the Daemon](../embed/running-the-daemon/).

## Install with the script

```sh
curl -fsSL https://get.cloacina.dev/install.sh | bash
```

The script downloads the release archive for your operating system and CPU from [GitHub Releases](https://github.com/colliery-io/cloacina/releases). It checks the SHA-256 checksum of the archive and installs the binary in `~/.cloacina/bin`. If that directory is not on your `PATH`, the script prints the line to add.

The script needs `curl` or `wget`, and `sha256sum` or `shasum`. Give options after `bash -s --`:

| Option | Default | Effect |
|--------|---------|--------|
| `--version vX.Y.Z` | the latest release | Install this release tag. |
| `--prefix DIR` | `$HOME/.cloacina` | Install the binary in `DIR/bin`. If you cannot write to `DIR`, the script uses `sudo`. |
| `--quiet` | off | Write no information messages. |

For example, `curl -fsSL https://get.cloacina.dev/install.sh | bash -s -- --prefix /usr/local` installs in `/usr/local/bin`. To install from a fork, set `CLOACINA_REPO=owner/repo`.

To upgrade, run the script again. It replaces the binary. To uninstall, delete `cloacinactl` from the `bin` directory, and remove the `PATH` line from your shell configuration.

## Platforms

Each release has binaries for these targets:

- `x86_64-unknown-linux-gnu`
- `aarch64-unknown-linux-gnu`
- `aarch64-apple-darwin`

On other platforms, for example Intel macOS or Windows, the script stops with an error. Build from source there.

## Build from source

```sh
cargo install cloacinactl
```

The crate is on crates.io. To build from the repository, use `cargo install --git https://github.com/colliery-io/cloacina cloacinactl`. Add `--tag vX.Y.Z` to build a release.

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

The agent and compiler images start with the first release after 0.12.0. See [Running the server image](../service/deploying-the-api-server/).

## Helm charts

Each release publishes two charts, with the release version:

| Chart | What it installs |
|-------|------------------|
| `oci://ghcr.io/colliery-io/charts/cloacina-server` | The server, with an optional PostgreSQL and an optional compiler |
| `oci://ghcr.io/colliery-io/charts/cloacina-agent` | A fleet of agents |

The agent chart starts with the first release after 0.12.0. See [Deploying to Kubernetes](../service/deploying-to-kubernetes/).
