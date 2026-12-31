---
title: "Set Private Package Sources"
description: "Let the builds of a tenant fetch from private git hosts, cargo registries and a Python index: cloacinactl tenant package-source, the operator's Secret, a source inside a VPC, and a worked example with a private monorepo"
sidebar:
  order: 29
---

The builds of a tenant fetch Rust crates, git dependencies and Python wheels.
A **package source** tells these builds where a private source is, and how to
log in to it. This guide shows a tenant admin how to set each kind of source
with `cloacinactl`. It shows an operator how to give the sources as a Secret
of their own. The last section is a worked example: a Rust package with git
dependencies from a private monorepo.

Package sources work with the Kubernetes actuator only. For how the build Job
uses them, see
[Private package sources: the fetch container](../running-the-compiler/#private-package-sources-the-fetch-container).

## Prerequisites

- A server that starts the builds of the tenants on Kubernetes
  (`fleet.actuator=kubernetes`, `fleet.compiler.enabled`).
- `cloacinactl`, and an API key with the permission `settings.manage` on the
  tenant: the `admin` role of the tenant, or a platform admin. See
  [Use CLI Profiles](../use-cli-profiles/).
- For a source with a credential: the secrets key of the server
  (`CLOACINA_SECRET_KEK`). Without it, the server refuses the source with
  `503 secrets_not_configured`. A source with a URL alone needs no key. See
  [Manage Secrets](../manage-secrets/).

## The kinds of source

| `--kind` | What the build fetches | Flags it needs | Optional flags |
|---|---|---|---|
| `git-https` | git dependencies from one host, over HTTPS | `--host`, `--token-file` | `--username` (default `x-access-token`) |
| `git-ssh` | git dependencies from one host, over SSH | `--host`, `--private-key-file`, `--known-hosts-file` | — |
| `cargo-registry` | crates from one cargo registry | `--url` (the index) | `--token-file` |
| `python-index` | Python wheels | `--url` | `--username`, `--password-file` |

Each command takes the tenant and a name for the source:

```text
$ cloacinactl tenant package-source set --help
Set a package source, or replace it. Each credential comes from a file (`-` for stdin), never from the command line

Usage: cloacinactl tenant package-source set [OPTIONS] --kind <KIND> <TENANT> <NAME>
```

- The name is 1 to 63 ASCII letters, digits, `-` and `_`. For a cargo
  registry, use the registry name that `Cargo.toml` uses.
- A credential comes from a file, never from the command line. Give `-` to
  read one credential from stdin.
- A URL must not hold a user name or a password. Give them with their own
  flags.
- A tenant has one Python index at most, and one git source of each kind per
  host. A second one gets `409 package_source_conflict`.
- `set` on a name that exists replaces each field of the source.

## Set a git host with an HTTPS token

Put the token in a file that only you can read. Then set the source:

```bash
cloacinactl tenant package-source set acme internal-git \
  --kind git-https \
  --host git.example.com \
  --token-file ./git-token
```

The host can have a port (`git.example.com:8443`). git logs in as
`x-access-token` with the token as the password. Give `--username` when the
host needs another user name.

A dependency in `Cargo.toml` then names the host with `https://`:

```toml
[dependencies]
shared-types = { git = "https://git.example.com/platform/shared.git", tag = "v1.4.0" }
```

## Set a git host with an SSH key

The fetch uses the key for its host only. It trusts the host keys that you
give, and no other. Get the host keys from a machine that you trust, and check
them:

```bash
ssh-keyscan -t ed25519 git.example.com > ./known_hosts
ssh-keygen -lf ./known_hosts
```

Then set the source:

```bash
cloacinactl tenant package-source set acme internal-git-ssh \
  --kind git-ssh \
  --host git.example.com \
  --private-key-file ./deploy-key \
  --known-hosts-file ./known_hosts
```

The host is a DNS name with no port. Use a deploy key with read access, and
no passphrase. A dependency in `Cargo.toml` then uses an `ssh://` URL:

```toml
[dependencies]
shared-types = { git = "ssh://git@git.example.com/platform/shared.git", tag = "v1.4.0" }
```

SSH uses TCP port 22. The `internet` egress rule of the build pods allows TCP
443 only. Add the CIDR of the git host to `fleet.compiler.egressCidrs`, which
allows each port.

## Set a cargo registry

The name of the source is the registry name. Give the index URL:
`sparse+https://`, `https://` or `ssh://`. With a token:

```bash
cloacinactl tenant package-source set acme acme-crates \
  --kind cargo-registry \
  --url sparse+https://cargo.example.com/api/v1/crates/ \
  --token-file ./cargo-token
```

With no token, for a registry that is open to the build pods:

```bash
cloacinactl tenant package-source set acme acme-crates \
  --kind cargo-registry \
  --url sparse+https://cargo.example.com/api/v1/crates/
```

A dependency in `Cargo.toml` names the registry:

```toml
[dependencies]
acme-auth = { version = "2.1", registry = "acme-crates" }
```

The build container also gets the index URL of each registry, with no token.
Thus `cargo` in the build reads the registry from the crates that the fetch
downloaded.

## Set a Python index

```bash
cloacinactl tenant package-source set acme pypi-internal \
  --kind python-index \
  --url https://pypi.example.com/simple \
  --username robin \
  --password-file ./pypi-password
```

`--username` and `--password-file` are optional. The compiler installs the
wheels that `requirements.lock` names from this index. With no Python index,
the builds of a tenant use PyPI.

The tenant `public` is the one exception. When `public` sets no Python index,
its builds use the index of the server (`fleet.compiler.python.indexUrl`,
`CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL`). No other tenant gets the index
of the server.

## List and remove sources

```bash
cloacinactl tenant package-source list acme
cloacinactl tenant package-source remove acme pypi-internal
```

`list` gives the name, the kind, the host, the URL, the user name and
`has_credential` of each source. It never gives a credential. `remove` asks
for a confirmation, unless you give `--force`. Each `set` writes the audit row
`package_source.set`, and each `remove` writes `package_source.delete`.

## When a change takes effect

The server writes the sources of the tenant into the Secret
`cloacina-package-sources` of the tenant namespace
(`cloacina-tenant-<tenant>`). It writes the Secret before each build. Thus a
change reaches the next build. A build that runs keeps what it read. To
rebuild a package with the new sources, upload a new version.

## A source inside a VPC: the URL-only form

A cargo registry or a Python index that is open inside your network needs no
credential. Set it with `--url` alone, as in the examples above. The server
then stores no credential, and needs no secrets key for it.

The build pods must reach the address. The `internet` egress rule leaves out
private address ranges. Add the CIDR of the source to
`fleet.compiler.egressCidrs`:

```yaml
fleet:
  compiler:
    egressCidrs:
      - 192.0.2.0/24   # the registry and the index
```

A git source always needs a credential: `git-https` needs a token, and
`git-ssh` needs a key.

## The operator's Secret

An operator can give the sources of a tenant as a Secret in the tenant
namespace, named `cloacina-package-sources-operator`. Use this form when a
secret manager writes your credentials into Kubernetes, for example the
External Secrets Operator.

When this Secret exists, the build reads it **in place of** the server's
Secret, whole. The sources that the tenant set through the API do not reach
the build while the operator's Secret exists. Delete the operator's Secret to
use them again.

The Secret has the same keys as the server's. A key that is missing or empty
means none:

| Key | Content |
|---|---|
| `git-credentials` | A git credential store file: one line `https://<user>:<token>@<host>` per git host over HTTPS. Percent-encode the user name and the token. |
| `known_hosts` | The `known_hosts` lines of each git host over SSH. |
| `ssh-key-<host>` | The private key of one git host over SSH. The host is a DNS name with no port. One key per host. |
| `cargo-config.toml` | One `[registries.<name>]` table with `index = "<url>"` per cargo registry. The URL holds no login. |
| `cargo-credentials.toml` | One `[registries.<name>]` table with `token = "<token>"` per registry that has a token. Each name must also be in `cargo-config.toml`. |
| `python-index-url` | The URL of the Python index, with `user:password@` in it when it needs a login. |

An example for the tenant `acme`:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: cloacina-package-sources-operator
  namespace: cloacina-tenant-acme
type: Opaque
stringData:
  git-credentials: |
    https://x-access-token:REPLACE_WITH_TOKEN@git.example.com
  cargo-config.toml: |
    [registries.acme-crates]
    index = "sparse+https://cargo.example.com/api/v1/crates/"
  cargo-credentials.toml: |
    [registries.acme-crates]
    token = "REPLACE_WITH_TOKEN"
  python-index-url: https://robin:REPLACE_WITH_PASSWORD@pypi.example.com/simple
```

The server cannot read Secrets, so it does not check this one. The fetch
container reads it at the start of each build. A key that the fetch cannot
read fails the build, for example a `cargo-config.toml` that is not TOML. The
reason names the Secret and the key, and never a credential.

## Where the credentials go

Each build Job of a package runs two containers:

1. The init container `fetch` mounts the operator's Secret and the server's
   Secret. It writes the git, SSH and cargo settings into a folder in memory.
   Then it downloads the crates, the git dependencies and the wheels. No code
   of the package runs in it.
2. The build container mounts neither Secret, and not the folder in memory.
   It builds offline from what the fetch downloaded. It runs the code of the
   package: `build.rs`, proc macros and the describe step.

Thus the credentials reach the fetch only. They are not in the environment or
on the file system of the build container. No answer of the API, log, build
record or error holds a credential.

## A source with a private CA

The server can have an extra CA file: `--extra-ca-bundle`, or the chart's
`extraCaBundle`. The fetch container then mounts the file too. In the fetch,
git, cargo and uv trust its CAs and the CA store of the compiler image. Thus a
private CA can sign the certificate of a git host, a cargo registry or a
Python index. You do not need a compiler image of your own. To set the file,
see [Transport security](../transport-security/).

A maintenance build runs the same two containers. After an upgrade, it
rebuilds from kept source each Rust package that the release before built.
Its fetch downloads the crates of each package that it may rebuild, with the
tenant's sources. Then the build container rebuilds offline.

When the fetch for one package fails, the other packages still get their
rebuild. That package stays in service and waits for a later maintenance
build, which tries the fetch again. The waits are 5, 20, 80 and 320 minutes,
so a source that is down for a few hours gets each try. The fifth failed
fetch comes about 7 hours after the first. Then the package needs a new
publish: `cloacinactl package list --needs-new-build` gives the reason,
which names the Secret and the source. Make the source reachable, then
publish the package again.

When the fetch cannot read the sources Secret, for example a
`cargo-config.toml` that is not TOML, it fetches for no package and marks
none. Each package waits 15 minutes, then the next maintenance build tries
again. The compiler log of the maintenance Job gives the reason. Fix the
Secret.

Some builds get no package sources:

- A build pod with `fleet.compiler.hardened=false`.
- A build of the Docker actuator.
- The constructor providers in `[metadata.providers]`, and the dependencies
  of a provider crate. They resolve in the build container.

## Upgrading from 0.13.0

- **Another tenant loses the Python index of the server.** In 0.13.0, each
  tenant used `fleet.compiler.python.indexUrl`. Now only `public` uses it. A
  tenant that builds Python packages from that index needs its own source:

  ```bash
  cloacinactl tenant package-source set <tenant> pypi --kind python-index --url <url>
  ```

- **The compiler image must match the server.** The server starts each build
  Job with new compiler flags (`--fetch-only`, `--fetch-dir`,
  `--fetch-private-dir`, `--package-sources`). Run the compiler image of the
  same release as the server. A compiler image of your own needs `git` and
  `openssh-client`.

## Worked example: git dependencies from a private monorepo

A team runs cloacina on Amazon EKS, with Aurora PostgreSQL as the database.
Its tenant is `analytics`. Its workflow package depends on two crates of a
private monorepo, `git.example.com/platform/monorepo`. The git host is in the
VPC, at `198.51.100.20`.

**1. The package.** Both crates come from one repository. Pin the tag, so
each build gets the same code:

```toml
# Cargo.toml of the workflow package
[dependencies]
platform-model = { git = "https://git.example.com/platform/monorepo.git", tag = "v3.2.0" }
platform-io = { git = "https://git.example.com/platform/monorepo.git", tag = "v3.2.0" }
```

cargo finds each crate by its name in the repository. Commit `Cargo.lock`, so
the fetch gets the same commit at each build. To build with the dependency
versions that the monorepo tested, see
[Use Crates of Your Repository in a Package](../use-crates-of-your-repository/).

**2. A token.** Make a read-only token for the repository on the git host.
Save it in a file with mode 600.

**3. The source.** A tenant admin of `analytics` runs:

```bash
cloacinactl tenant package-source set analytics monorepo \
  --kind git-https \
  --host git.example.com \
  --token-file ./monorepo-token
```

**4. The network.** The git host has a private address, so the `internet`
egress rule leaves it out. The operator adds it to the values of the chart:

```yaml
fleet:
  compiler:
    egressCidrs:
      - 198.51.100.20/32
```

**5. The build.** Pack and publish the package as usual:

```bash
cloacinactl --tenant analytics package publish ./analytics-jobs
```

The init container `fetch` clones the monorepo with the token. The build
container then builds offline, with no token.

**6. A failed fetch.** If the token is wrong, the build fails. Run
`cloacinactl package inspect <id>`. `build_error` starts with
``the fetch step with the package sources of the Secret `cloacina-package-sources` failed``.
The error of git follows, with `***` in place of the token.

To fix it, set a new token with the same `set` command, and upload a new
version.

**The operator's form.** The team keeps its tokens in AWS Secrets Manager.
The External Secrets Operator writes them into Kubernetes. The operator then
writes `cloacina-package-sources-operator` in `cloacina-tenant-analytics`,
with a `git-credentials` key, in place of step 3:

```text
https://x-access-token:<token>@git.example.com
```

**SSH in place of HTTPS.** For a deploy key, use `--kind git-ssh` and
`ssh://git@git.example.com/platform/monorepo.git` in `Cargo.toml`. The
`egressCidrs` entry above allows port 22 too.

## Related

- [Running the Compiler](../running-the-compiler/): the build Job, its
  network policy and its resources.
- [Package Manifest](../../../reference/package-manifest/#metadatabuild): the
  build limits of a package.
- [HTTP API: Package sources](../../../reference/http-api/#package-sources).
- [CLI reference](../../../reference/cli/).
