---
title: "The Release Gate"
description: "The check that compares a pull request with the last release, what it compares, how to mark an intended break in the changelog, and how a release bump moves the changelog."
sidebar:
  order: 63
---

While Cloacina is 0.x, a patch release breaks nothing. A minor release can break, and `CHANGELOG.md` names each break. The release gate enforces this rule on each pull request. It compares the head with the last release tag and lists each change that can break a user. It fails when the changelog does not name a break.

The [Compatibility Promise](../../reference/compatibility-promise/) says what a release can change. The gate checks the parts of it that a diff shows.

The gate is `scripts/check_release_compat.py`. The workflow `.github/workflows/release-gate.yml` runs it on each pull request to `main` and to an integration branch (`burn-down-*`). At release, the `verify-version` job of `.github/workflows/unified_release.yml` runs it.

## What it compares

The base is the last `v*` tag that the head can reach (`git describe --tags --abbrev=0 --match 'v*'`). The gate reads each file at the tag with `git show <tag>:<path>` and compares it with the head.

| Surface | Files | A break: needs an entry | Reported, no entry needed in a minor |
|---|---|---|---|
| HTTP API | `docs/public/openapi.json` | an operation removed; a parameter removed or made required; a response status removed; a request field removed, made required, or newly required; a field type changed; an enum value removed; a response field that may now be `null`; a request field that may no longer be `null` | an enum value added to a response |
| Chart values | `charts/cloacina-server/values.yaml`, `charts/cloacina-agent/values.yaml` | a key removed or renamed; a value that became a map | a default changed |
| Chart render | the release's `values.yaml` of each chart | `helm template` of the head chart with that file fails | the head chart refuses it with its own `fail` or `required` message |
| Metrics | `docs/src/content/docs/reference/metrics-catalog.md` | a metric removed or renamed; a label removed; a kind changed | |
| Version constants | `plugin_interface(version = …)`, `AGENT_PROTOCOL_VERSION`, `DELIVERY_PROTOCOL_VERSION`, `PACKAGE_DESCRIPTION_VERSION`, the `*_INTERFACE_VERSION` constants of `crates/cloacina-constructor-contract` | a number changed | |
| Migrations | `crates/cloacina/src/database/migrations/{postgres,sqlite}/` | a folder added (an upgrade note) | |
| Server flags | `docs/flags/cloacina-server.json` (the output of `cloacina-server emit-flags`) and the server code. For a release that has no such file, the gate reads `crates/cloacina-server/src/main.rs` and compares a default only when the code writes it as a literal | a flag removed or renamed; its environment variable removed or renamed; an environment variable the code no longer names | a default changed |

Some checks read the head only. They fail, and you cannot mark them:

- A metric name or label in the code that is not in the metrics catalog, or a catalog row that no code registers or records. The code is every `.rs` file under `crates/`, except the `tests` and `benches` folders, the `tests.rs` files, and each file from its first `#[cfg(test)]` module on. A metric name must be a string literal or a `const` of the same file.
- A released migration folder that is removed, renamed, or has a changed `up.sql`.
- A flag page ([server](../../reference/server-flags/), [cloacinactl](../../reference/cloacinactl-flags/), [agent](../../reference/agent-flags/), [compiler](../../reference/compiler-flags/)) that is different from its file in `docs/flags/`. To write the pages again from those files, run `python3 scripts/check_release_compat.py flags --write`. To check them only, use `flags --check`. After a change to a command, run `angreal docs flags`: it builds the four binaries, writes `docs/flags/` again, then the pages. CI runs `angreal docs flags --check`, which compares the files with the code.
- A changelog with no `## [Unreleased]` section.

## Mark an intended break

Write the name of the thing in backticks in `## [Unreleased]` of `CHANGELOG.md`:

- Put a break under `### Changed (breaking)`, with the step that the user does.
- Put a migration under `### Upgrade notes`.

The gate ignores a name in a different section. One entry can name more than one thing. Each failure tells you the name to write and the section, for example:

```text
FAIL charts/cloacina-server/values.yaml: value `server.drainSeconds` removed or renamed since v0.13.0; name `server.drainSeconds` under `## [Unreleased]` / `### Changed (breaking)`
```

The names that the gate looks for:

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
python3 scripts/check_release_compat.py --base v0.12.0   # against another tag
python3 scripts/check_release_compat.py --skip-render    # with no helm
python3 scripts/check_release_compat.py --warn-only      # report, and exit 0
python3 -I scripts/tests/test_check_release_compat.py    # its unit tests
```

The render needs `helm` and the chart dependencies (`helm dependency update charts/cloacina-server`).

The exit codes are:

| Code | Meaning |
|---|---|
| 0 | Nothing fails. |
| 1 | A check fails. |
| 2 | The gate cannot find a `v*` tag, or the base tag does not exist. |

A clone needs the tags: run `git fetch --tags`, or set `fetch-depth: 0` in a workflow.

The workflow has a switch, `RELEASE_GATE_WARN_ONLY`. If it is `"true"`, the gate shows its failures as warnings and the job passes. If it is `"false"`, a failure fails the job. At release, a failure always fails the job.

`ci.yml` does not run on a pull request that changes only `docs/**`, `*.md` or `CHANGELOG.md`. The release gate has no such filter. So a pull request that changes only the changelog or the metrics catalog runs the gate.

## A release bump

`angreal release bump X.Y.Z` sets every version touchpoint to `X.Y.Z` and moves the changelog:

- `## [Unreleased]` becomes `## [X.Y.Z] - <date>`, without its empty subsections.
- A new empty `## [Unreleased]`, with `### Changed (breaking)` and `### Upgrade notes`, goes above it.

The workspace version can be different from the last tag. This is true for the bump pull request and for each pull request after it, until the tag. Then the gate reads `## [X.Y.Z]` in place of `## [Unreleased]`. It also fails when:

- `CHANGELOG.md` has no `## [X.Y.Z]`, or no `## [Unreleased]` above it.
- `## [Unreleased]` has entries, because they are not in the release.
- The release is a patch (the same minor as the last tag), and the gate lists a change, marked or not. Make a minor release instead.
- The release is a patch, and `## [X.Y.Z]` has entries under `### Changed (breaking)`.

At release, `verify-version` runs `python3 scripts/check_release_compat.py --release vX.Y.Z`. The base is the tag before `vX.Y.Z`, and the same rules apply. The gate also fails when `vX.Y.Z` is not the workspace version.
