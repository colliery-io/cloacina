---
title: "Workflow Versioning"
description: "How a workflow gets a version from its content, what changes it, and the limits of that version"
sidebar:
  order: 1
---

Each workflow has a version computed from its content. Cloacina records the
version and reports a change; it does not decide what a change means. What to do
when a workflow changes is left to you.

## What goes into the version

`Workflow::calculate_version()` (`crates/cloacina/src/workflow/mod.rs`) feeds
three groups into one hash and writes it as 16 hex digits:

1. **Topology**: each task id and its dependencies, both sorted.
2. **Task definitions**: each task id, its dependencies and its code
   fingerprint, when the task has one.
3. **Configuration**: the workflow name, the tenant, the description, the tags
   (sorted by key), and the priority when one is declared.

The code fingerprint comes from `#[task]` at compile time. It hashes the token
text of the parameter types, the return type and the body, and whether the
function is async. The function name is not part of it. Because it hashes tokens,
a change of whitespace or of a normal comment does not change it; a change to the
code does. A task with no fingerprint (one that does not come from `#[task]`)
adds only its id and dependencies.

Retry policies, time limits and trigger rules are not in the hash. Neither are
the params bound by a [workflow instance](../../primitives/scheduling/workflow-instances/).

## Where it is used

`build()` and `finalize()` set the version on the workflow's metadata. Each
execution stores the version it ran with in `workflow_executions.workflow_version`.
When an execution starts and the version differs from the one of the last
execution of the same workflow, the scheduler logs the change
(`Workflow '<name>' version changed: <old> -> <new>`).

## Limits

- **Change detection, not identity across builds.** The hash uses Rust's
  `DefaultHasher`, whose algorithm is not fixed between Rust releases. The same
  source built with another toolchain can give another version. Compare versions
  from the same build to find a change; do not treat one as a stable id across
  toolchains.
- **The code of a called function is not seen.** The fingerprint covers the task
  body. A change inside a helper function that the task calls does not change
  the version.
- **No policy.** Cloacina does not block, migrate or keep apart executions of
  two versions. For packages, which version runs is set by the package version,
  not by this hash (see [Package](../../primitives/packaging/package/)).
