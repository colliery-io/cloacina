---
title: "The Release Gate"
description: "The check that compares a pull request with the last release, what it compares, how to mark an intended break in the changelog, and how a release bump moves the changelog."
sidebar:
  order: 63
---

While Cloacina is 0.x, a patch or a minor release can break, and `CHANGELOG.md` names each break. The release gate lists each change since the last release tag that can break a user. It fails when the changelog does not name a break. It checks the parts of the [Compatibility Promise](../../reference/compatibility-promise/) that a diff shows.

The gate is `scripts/check_release_compat.py`. The job `Repository Checks` of `.github/workflows/ci.yml` runs it on each pull request to `main` and to an integration branch (`burn-down-*`). The job also runs it in the merge queue (see [CI and the Merge Queue](../ci/)). At release, the `verify-version` job of `.github/workflows/unified_release.yml` runs it.

## What it compares

The base is the last `v*` tag that the head can reach. The gate compares each file at the tag with the head.

| Surface | Files | A break: needs an entry | Reported, no entry needed in a minor |
|---|---|---|---|
| HTTP API | `docs/public/openapi.json` | an operation removed; a parameter removed or made required; a response status removed; a request field removed, made required, or newly required; a field type changed; an enum value removed; a response field that may now be `null`; a request field that may no longer be `null` | an enum value added to a response |
| Chart values | `charts/cloacina-server/values.yaml`, `charts/cloacina-agent/values.yaml` | a key removed or renamed; a value that became a map | a default changed |
| Chart render | the release's `values.yaml` of each chart | `helm template` of the head chart with that file fails | the head chart refuses it with its own `fail` or `required` message |
| Metrics | `docs/src/content/docs/reference/metrics-catalog.md` | a metric removed or renamed; a label removed; a kind changed | |
| Version constants | `plugin_interface(version = …)`, `AGENT_PROTOCOL_VERSION`, `DELIVERY_PROTOCOL_VERSION`, `PACKAGE_DESCRIPTION_VERSION`, the `*_INTERFACE_VERSION` constants of `crates/cloacina-constructor-contract` | a number changed | |
| Migrations | `crates/cloacina-storage/src/database/migrations/{postgres,sqlite}/` | a folder added (an upgrade note) | |
| Server flags | `docs/flags/cloacina-server.json` (the output of `cloacina-server emit-flags`) and the server code. For a release that has no such file, the gate reads `crates/cloacina-server/src/main.rs` and compares a default only when the code writes it as a literal | a flag removed or renamed; its environment variable removed or renamed; an environment variable the code no longer names | a default changed |

Some checks read the head only. They fail, and you cannot mark them:

- A metric name or label in the code that is not in the metrics catalog. A catalog row that no code registers or records. A metric name must be a string literal or a `const` of the same file.
- A change to a released migration folder: you remove it, rename it, or change its `up.sql`.
- A flag page ([server](../../reference/server-flags/), [cloacinactl](../../reference/cloacinactl-flags/), [agent](../../reference/agent-flags/), [compiler](../../reference/compiler-flags/)) that is different from its file in `docs/flags/`. To write the pages again from those files, run `python3 scripts/check_release_compat.py flags --write`. To check them only, use `flags --check`. After a change to a command, run `angreal docs flags`: it builds the four binaries, writes `docs/flags/` again, then the pages. CI runs `angreal docs flags --check`, which compares the files with the code.
- A changelog with no `## [Unreleased]` section.
- An entry file of `changelog.d/` with no `### <section>` heading. A heading that is not a section of the changelog, or that has no entry, fails too.

A migration that is on the base branch does not change either, released or not. Diesel does not run a changed migration again on a database that ran it, so that database keeps the old shape. A CI step (`scripts/check_migrations_frozen.py`) fails when a pull request or a merge group changes or removes such a file. Write a new migration.

A new migration leaves the server of the previous minor working, and it does not block the runs. A CI step (`scripts/check_migration_compat.py`) reads each `up.sql`. It fails for these statements:

- A drop, a rename, `SET NOT NULL`, a `NOT NULL` column with no default, a unique index or a constraint. Add a line `-- compat: <why the previous minor keeps working>` to the file to let it pass.
- An `UPDATE` or an `INSERT ... SELECT` that fills a table that grows with the runs, for example `workflow_executions` or `task_executions`. All pending migrations run in one transaction. Thus the lock of the fill stays until the commit, and each read and write of the runs waits. Leave the old rows as they are, and let the code read them. If the fill must stay, measure it on a large table. Then write the time in the line: `-- compat: 44 s at 1 million runs, <why the fill is needed>`.

## Mark an intended break

Write the name of the thing in backticks in a changelog entry. An entry is a new file in `changelog.d/`, for example `changelog.d/drop-log-format.md`:

```markdown
### Changed (breaking)

- The chart value `server.logFormat` is gone. Set `server.log.format`.
```

- Put a break under `### Changed (breaking)`, with the step that the user does.
- Put a migration under `### Upgrade notes`.

Each pull request adds a file of its own, so two pull requests do not conflict in `CHANGELOG.md`. The gate reads the files together with `## [Unreleased]` of `CHANGELOG.md`, and an entry written there marks a break too. The gate ignores a name in a different section. One entry can name more than one thing. Each failure tells you the name to write and the section. The names that the gate looks for:

| Change | Name |
|---|---|
| An operation, or a parameter or status of it | `DELETE /v1/tenants/{tenant_id}/workflows/{name}/{version}` |
| A field of a schema | `CreateKeyRequest.role`, or the operation |
| A chart value | `server.logFormat` (or `cloacina-server.server.logFormat`) |
| A render with the old values | `charts/cloacina-server/values.yaml` |
| A metric or a label of it | `cloacina_tasks_total` |
| A version constant | `AGENT_PROTOCOL_VERSION`, `plugin_interface` |
| A migration | its number, `064`, or its folder name |
| A flag or an environment variable | `--default-executor` or `CLOACINA_DEFAULT_EXECUTOR` |

A changed default needs no entry in a minor release. If the user must do something because of it, write that under `### Upgrade notes`.

## Run it

```sh
pip install pyyaml
python3 scripts/check_release_compat.py                  # against the last v* tag
python3 -I scripts/tests/test_check_release_compat.py    # its unit tests
```

For each option, run `python3 scripts/check_release_compat.py --help`. The render needs `helm` and the chart dependencies (`helm dependency update charts/cloacina-server`). The exit code is 0 when nothing fails, 1 when a check fails, and 2 when the gate cannot find the base tag.

A clone needs the tags: run `git fetch --tags`, or set `fetch-depth: 0` in a workflow.

The workflow switch `RELEASE_GATE_WARN_ONLY` set to `"true"` shows failures as warnings, and the job passes. At release, a failure always fails the job.

The release gate has no path filter. It also runs on a pull request that changes only `docs/**`, `*.md` or `CHANGELOG.md`.

## The upgrade test

A release needs the job `rolling-upgrade` of `.github/workflows/nightly.yml` to be green. Before it publishes, the release workflow starts the nightly workflow. A red upgrade test stops the release.

The job installs the last release before the tag on k3s, with two server replicas and two teams that run executions. Then it upgrades the deployment to the tag in the [upgrade order](../../reference/compatibility-promise/#upgrade-order). It reports each check by name (`angreal test bdd upgrade`, `features/upgrade/`). While the last release is before 0.13.0, the job only writes a notice: the upgrade to 0.13.0 is a full stop.

With `upgrade_mode=full-stop`, a manual run of the nightly workflow does the full-stop steps (`angreal test bdd upgrade --mode full-stop`). These are the steps of the upgrade from 0.12 to 0.13.0 in [Deploying to Kubernetes](../../how-to/service/deploying-to-kubernetes/#upgrades). With `upgrade_previous_ref=vX.Y.Z`, the job upgrades from that release. It takes the server image, the chart and `cloacinactl` of the release. It builds the agent and compiler images from the tag when the release has none.

## A release bump

`angreal release bump X.Y.Z` changes `## [Unreleased]` to `## [X.Y.Z] - <date>`, and adds a new empty `## [Unreleased]` above it. It moves the entry of each file of `changelog.d/` to the end of its section of `## [X.Y.Z]`. The entries go in the order of the file names. It removes the files, and `changelog.d/README.md` stays. Until the tag, the gate reads `## [X.Y.Z]` in place of `## [Unreleased]`. It also fails when:

- `CHANGELOG.md` has no `## [X.Y.Z]`, or no `## [Unreleased]` above it.
- `## [Unreleased]` has entries, or `changelog.d/` has entry files.
- At release (`--release vX.Y.Z`), `vX.Y.Z` is not the version in `Cargo.toml`.
