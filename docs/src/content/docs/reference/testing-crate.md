---
title: "cloacina-testing API Reference"
description: "API documentation for the cloacina-testing crate — no-database test utilities for Cloacina workflows"
sidebar:
  order: 30
---

The `cloacina-testing` crate gives a small test runner that runs in your test
process. It runs tasks in dependency order, with no database, no scheduler
and no background threads. Use it for unit tests of task logic.
[Testing Workflows](../../how-to/embed/testing-workflows/) shows how to use it.

```toml
[dev-dependencies]
cloacina-testing = "0.15"
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

The [generated API reference](../api/rust/cloacina-testing/) gives each type
and its behaviour. It has `TestRunner` and its rules, `TestResult` and its
assertion helpers, `TaskOutcome` and `TestRunnerError`. It also has the
boundary and mock types: `BoundaryEmitter`, `ComputationBoundary`,
`MockDataConnection` and `ConnectionDescriptor`.
