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

`Workflow::calculate_version()` (`crates/cloacina/src/workflow/mod.rs`) hashes
these parts with SHA-256 and writes the first 8 bytes of the digest as 16 hex
digits:

1. **Configuration**: the workflow name, the tenant, the package, the
   description, the tags (sorted by key), and the priority when one is
   declared.
2. **Tasks**, sorted by namespace: each task namespace, its dependencies
   (sorted), its code fingerprint when the task has one, and its trigger rules.

The input is text: the line `cloacina-workflow-version-v1`, then each part as
`<tag> <byte length>`, a new line, the part's text and a new line. The tags are
`name`, `tenant`, `package`, `description`, `tag-key`, `tag-value`,
`priority`, `task`, `dependency`, `fingerprint` and `rules`. The trigger rules
are compact JSON. The task code fingerprint uses the same encoding (see the
[macro reference](../../../reference/macros/)).

The code fingerprint comes from `#[task]` at compile time. It hashes the token
text of the parameter types, the return type and the body, and whether the
function is async. The function name is not part of it. Because it hashes tokens,
a change of whitespace or of a normal comment does not change it; a change to the
code does. A task with no fingerprint (one that does not come from `#[task]`)
adds only its namespace, dependencies and trigger rules.

Retry policies and time limits are not in the hash. Neither are the params
bound by a [workflow instance](../../primitives/scheduling/workflow-instances/).

## Where it is used

`build()` and `finalize()` set the version on the workflow's metadata. Each
execution stores the version it ran with in `workflow_executions.workflow_version`.
When an execution starts and the version differs from the one of the last
execution of the same workflow, the scheduler logs the change
(`Workflow '<name>' version changed: <old> -> <new>`).

## Limits

- **The same source gives the same version.** The hash is SHA-256 of a defined
  input, so a new Rust release does not change it. A change of the token text
  that `quote` gives for a task body changes the task fingerprint, and so the
  version.
- **The code of a called function is not seen.** The fingerprint covers the task
  body. A change inside a helper function that the task calls does not change
  the version.
- **No policy.** Cloacina does not block, migrate or keep apart executions of
  two versions. For packages, which version runs is set by the package version,
  not by this hash (see [Package](../../primitives/packaging/package/)).

## Package versions

A package has one version in service. A new version takes its place when its
build succeeds and the server loads it. When that load fails, the server
goes back to the version that was in service, with no step by a person, and
the workflow keeps running on it. The version that failed is retired with
the reason, which `cloacinactl package versions` shows. A first version
whose load fails has nothing to go back to: no version is in service. The
[reconciler pipeline](../../service/reconciler-pipeline/#failures) has the
full rule.

A pause of a workflow holds across versions. A new version of a paused
workflow is paused when it comes into service, and so is the version that a
return or an activation puts back. A resume during the build of the new
version counts: the new version is then not paused.

While a workflow is paused, `cloacinactl workflow run` is refused, and no cron
schedule, poll trigger, reactor subscription or backfill starts an execution.
They wait for the resume. The catch-up policy of a cron schedule then decides
about the fires in between, as after a pause of the schedule. A reactor
firing waits until the end of its retention time. A fire by hand
(`cloacinactl trigger fire`) skips each paused workflow, starts the others and
names the skipped ones. It is refused when each workflow of the trigger is
paused.
