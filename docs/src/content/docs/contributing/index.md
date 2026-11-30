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

If your change is more than a small fix, open a GitHub issue first. Tell the maintainers what you plan to do. They can then give feedback before you write code, and two people do not do the same work.

## Development tools

The project uses [angreal](https://github.com/angreal/angreal) for its tasks: build, test, docs and demos. Install it:

```bash
pip install angreal
```

To see all the tasks, run `angreal tree`.

## Make your change

1. Fork the repository.
2. Make a branch for your change.
3. Make your change.
4. Write or update the tests. A `cloacina-server` test that makes a tenant, a build role or a server role on Postgres holds a `Cleanup` (`crates/cloacina-server/src/tests/role_cleanup.rs`) and gives it each name. Postgres roles belong to the whole cluster: when you drop a scratch database, its roles stay. The guard drops them at the end of the test, also when the test fails. To run the server's lib tests on a scratch database, build them with `CLOACINA_SERVER_TEST_DATABASE_URL` set to its URL. To run the Postgres tests of `cloacina-python` (`postgres_bindings` in `crates/cloacina-python/tests/python_package.rs`) on a scratch database, run them with `CLOACINA_PYTHON_TEST_DATABASE_URL` set to its URL; without it they use the dev database `cloacina` on port 15432.
5. Make sure that all the tests pass.
6. Update the documentation.

Follow the code style and the patterns that the code has now. Write comments and API documentation for the code that you add.

## Documentation

Each change that adds a feature or changes a behaviour also updates the documentation. This can be a how-to guide, an explanation page or a tutorial. The maintainers do not merge a pull request until its documentation is complete. For the structure, the style and the docs tasks, see [Documentation](documentation/).

- **A new Prometheus metric**: add a row to the [metrics catalog](../reference/metrics-catalog/), with the metric, its labels and one example PromQL query. The `metrics-format` CI job (`angreal test metrics-format`) checks the exposition format. The [release gate](release-gate/) fails when the catalog does not have a metric or a label of the code. It also fails when a catalog row has no code.
- **A change to the HTTP API, a chart value, a metric, a version constant, a migration or a server flag**: see the [release gate](release-gate/). A break needs a `CHANGELOG.md` entry that names it.
- **A Postgres migration that changes `delivery_outbox`**: also change `cloacina_global.delivery_outbox`, with `IF EXISTS`. The server does not start while the two tables are different. See [the global schema](../reference/database-admin/#the-global-schema-server-only).

## Submit your change

1. Open a pull request. Describe your change, and name the issues that it is about.
2. Make sure that the CI checks pass.
3. A maintainer reviews the pull request. Make the changes that the review asks for.
