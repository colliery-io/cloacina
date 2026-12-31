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

## Members of a constructor provider

`TaskMemberRunner` and `TriggerMemberRunner` run one member of a provider in
the test process. A test gives the config as a JSON object. Each key is the
name of a `#[config]` field, as in `config = { … }` of a workflow.

```rust
use cloacina_testing::{TaskMemberRunner, TriggerMemberRunner};
use serde_json::json;

let member = TaskMemberRunner::new::<WriteFile>(json!({ "path": "/tmp/out.txt" }));
let context = member.run(json!({ "contents": "one" })).await?;
assert_eq!(context["written_bytes"], 3);

let trigger = TriggerMemberRunner::new::<NewFiles>(json!({ "folder": "/tmp/in" }));
let first = trigger.poll(None).await?;
let second = trigger.poll(first.cursor).await?;
assert!(!second.fired);
```

| Call | Result |
|------|--------|
| `TaskMemberRunner::new::<M>(config)` | The task member `M` with its config |
| `run(context)` | `Ok` with the returned context, or `Err` with the `ConstructorError` of the member and its retry hint |
| `TriggerMemberRunner::new::<M>(config)` | The trigger member `M` with its config |
| `poll(cursor)` | `Ok` with a `MemberPoll`, or `Err` with the `ConstructorError` of the member |

A `MemberPoll` has `fired`, `context` and `cursor`. `context` has the keys that
the member set. Give `cursor` to the next `poll`, as the engine does.

A field that the config leaves out gets its default. `new` panics when the
loader refuses the config too. The message names the field. These are the
causes:

- A key is not a field of the member.
- A field with no default has no value.
- A value has a different type.
- The type of a field is not a string, a boolean, an integer or a float.

The member runs on your machine, not in the WASM sandbox. No grant limits it.
To test the grants, run the member
[in the sandbox](../../how-to/constructors/author-a-provider/#a-member-in-the-sandbox).
The crate has no such helper for accumulator and reactor members.

