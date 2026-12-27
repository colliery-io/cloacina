---
title: "Contributing to Cloacina"
description: "How to contribute to Cloacina"
sidebar:
  order: 60
reviewer: "dstorey"
review_date: "2026-05-18"
---

This section tells you how to contribute to Cloacina.

## Before you start

If your change is more than a small fix, open a GitHub issue first, and tell the maintainers what you plan to do.

## Development tools

The project uses [angreal](https://github.com/angreal/angreal) for its tasks: build, test, docs and demos. Install it:

```bash
pip install angreal
```

To see all the tasks, run `angreal tree`.

## Make your change

1. Make a branch for your change.
2. Write or update the tests. A `cloacina-server` test that makes Postgres roles must drop them with a `Cleanup` (`crates/cloacina-server/src/tests/role_cleanup.rs`), also when it fails. To see the roles a run leaves, run `scripts/check_test_roles.sh save <file>` before the tests and `scripts/check_test_roles.sh compare <file>` after them; it reads `CLOACINA_SERVER_TEST_DATABASE_URL`, and `PSQL` names the `psql` binary. The Postgres tests of `cloacina-python` are `postgres_bindings` in `crates/cloacina-python/tests/python_package.rs`. To run them on a scratch database, set `CLOACINA_PYTHON_TEST_DATABASE_URL` to its URL. Without it, they use the dev database `cloacina` on port 15432.
3. Make sure that all the tests pass.
4. Update the documentation.

Follow the code style and the patterns that the code has now. Write comments and API documentation for the code that you add.

## Documentation

Each change that adds a feature or changes a behaviour also updates the documentation. This can be a how-to guide, an explanation page or a tutorial. The maintainers do not merge a pull request until its documentation is complete. For the structure, the style and the docs tasks, see [Documentation](documentation/).

- **A change to the containers or the components of a feature**: update the C4 diagram of the feature in the same pull request. See [C4 Diagrams](c4-diagrams/).
- **A new Prometheus metric**: add a row to the [metrics catalog](../reference/metrics-catalog/), with the metric, its labels and one example PromQL query. The `metrics-format` CI job (`angreal test metrics-format`) checks the exposition format. The [release gate](release-gate/) fails when the catalog does not have a metric or a label of the code. It also fails when a catalog row has no code.
- **A change to the HTTP API, a chart value, a metric, a version constant, a migration or a server flag**: see the [release gate](release-gate/). A break needs a changelog entry that names it.
- **A change that a user sees**: add a changelog entry as a new file in `changelog.d/`, not as a line in `CHANGELOG.md`. The file has a section heading (`### Added`, `### Changed`, `### Fixed` and so on) and the entry under it. See `changelog.d/README.md`. Two pull requests then do not conflict in the changelog.
- **A Postgres migration that changes `delivery_outbox`**: also change `cloacina_global.delivery_outbox`, with `IF EXISTS`. The server does not start while the two tables are different. See [the global schema](../reference/database-admin/#the-global-schema-server-only).

## Submit your change

1. Open a pull request. Describe your change, and name the issues that it is about.
2. Make sure that the CI checks pass. See [CI and the Merge Queue](ci/) for the checks that run and when.
3. A maintainer reviews the pull request. Make the changes that the review asks for.
