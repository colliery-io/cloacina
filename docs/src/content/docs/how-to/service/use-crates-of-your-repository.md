---
title: "Use Crates of Your Repository in a Package"
description: "Build a Rust package whose tasks call other crates of your repository: git dependencies, the lock file of the repository, and the commands of a CI job"
sidebar:
  order: 17
---

A package archive holds the package folder only. Thus a package cannot use
another crate of your repository with a `path` that leaves the folder, or with
`workspace = true`. This guide shows how a package uses these crates as git
dependencies, with the dependency versions that the repository tested.

The example is a repository with the package in `packages/orders-jobs`:

```text
Cargo.toml                 the [workspace] of the crates
Cargo.lock                 the tested versions
crates/orders-model/
crates/orders-io/          the tasks call this crate
packages/orders-jobs/
  Cargo.toml
  package.toml
  src/lib.rs
```

## Prerequisites

- `cloacinactl`, `git` and a Rust toolchain on your `PATH`.
- A compiler that can read the git repository. For a private repository, see
  [Set Private Package Sources](../set-private-package-sources/).
- A compiler that builds with `--locked`. The Helm chart sets this flag. For
  other compilers, see
  [The lock of a package](../running-the-compiler/#the-lock-of-a-package).

## Step 1: Name the crates as git dependencies

In `packages/orders-jobs/Cargo.toml`, name each crate that the package uses
directly. Give the URL of the repository and a commit that the repository has:

```toml
[package]
name = "orders-jobs"
version = "0.1.0"
edition = "2024"

[features]
default = ["packaged"]
packaged = []

[dependencies]
cloacina-workflow = { version = "0.15", features = ["packaged", "macros"] }
cloacina-workflow-plugin = "0.15"
serde_json = "1.0"
orders-io = { git = "https://git.example.com/platform/orders.git", rev = "46ae6757ea920232ad85900dd071b4ae40d61481" }

[workspace]
```

- cargo finds `orders-io` by its name in the repository. It also finds
  `orders-model`, which `orders-io` uses by `path`.
- The empty `[workspace]` separates the package from the `[workspace]` of
  the repository. Without it, cargo gives an error.
- The crates in `crates/` can use `workspace = true`. The build has the full
  repository for a git dependency.
- `package.toml` needs no change.

## Step 2: Copy the lock file of the repository

Without a `Cargo.lock`, the build takes the newest versions that agree with
`Cargo.toml`. They can differ from the versions that your repository tested.

Copy the lock file into the package. Then run `cargo metadata` one time:

```bash
cp Cargo.lock packages/orders-jobs/Cargo.lock
cargo metadata --format-version 1 \
  --manifest-path packages/orders-jobs/Cargo.toml > /dev/null
```

cargo keeps the versions of the copied lock. It adds the git dependencies and
the crates that only the package uses. It removes the crates that the package
does not use.

cargo changes a version of the lock only when a dependency needs a newer one.
It prints a line for each change:

```text
    Updating serde_json v1.0.120 -> v1.0.158
```

To keep one version in both places, update that crate in the lock file of the
repository.

## Step 3: Let CI write the commit

The commit in `rev` must agree with the lock file and with the code that you
tested. In CI, write the commit of the checkout into `rev`, then do step 2.
Run this from the root of the repository, after the push of the commit:

```bash
set -eu
package=packages/orders-jobs
commit=$(git rev-parse HEAD)

sed -i.bak -E "s/rev = \"[0-9a-f]{40}\"/rev = \"$commit\"/" "$package/Cargo.toml"
rm "$package/Cargo.toml.bak"

cp Cargo.lock "$package/Cargo.lock"
cargo metadata --format-version 1 \
  --manifest-path "$package/Cargo.toml" > /dev/null

cloacinactl --tenant my_tenant package publish "$package"
```

The `sed` command changes each `rev` of the file. Use it only when all git
dependencies of the package come from this repository.

### A tenant that refuses dirty packages

The commands above change two files of the checkout. Thus the source of the
package has `dirty = true`, and `package versions` shows `+dirty` after the
commit. A tenant with the setting `refuse_dirty_packages` refuses the package.

For such a tenant, do not change the files in CI. Do this in place of it:

1. Push the change of the crates.
2. Write the commit of that change into `rev`, and do step 2.
3. Commit `Cargo.toml` and `Cargo.lock` of the package.
4. Publish the package from the new commit.

## Troubleshooting

| Message | Cause | Fix |
|---|---|---|
| ``comes from a Cargo workspace (`workspace = true`)`` | A key of the package takes its value from the `[workspace]` of the repository | Copy the value into the `Cargo.toml` of the package. For a crate of the repository, use step 1 |
| `which is outside the package folder` | A `path` leaves the package folder | Use a git dependency, as in step 1 |
| `current package believes it's in a workspace when it's not` | The package has no `[workspace]` | Add an empty `[workspace]` |
| `Cargo.lock of the package does not agree with its Cargo.toml` | `Cargo.toml` changed after step 2 | Do step 2 again |

## Related

- [Creating Your First Package](../creating-your-first-package/#one-folder): the
  rules for paths in a package.
- [Set Private Package Sources](../set-private-package-sources/#worked-example-git-dependencies-from-a-private-monorepo):
  the token, the network and the build of a private repository.
