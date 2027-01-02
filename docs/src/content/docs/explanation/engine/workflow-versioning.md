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
- **No policy.** This hash decides nothing: it does not block, migrate or keep
  apart executions. For packages, the package version sets which code runs (see
  [Package versions](#package-versions)).

## Package versions

A package has one version in service. A new version takes its place when its
build succeeds and the server loads it. When that load fails, the server
goes back to the version that was in service, with no step by a person, and
the workflow keeps running on it. The version that failed is retired with
the reason, which `cloacinactl package versions` shows. A first version
whose load fails has nothing to go back to: `package versions` shows it as
`not loaded` with the reason, and the server tries its load again. The
[reconciler pipeline](../../service/reconciler-pipeline/#failures) has the
full rule.

### Executions that are open at a change

An execution ends on the package version that it started with. When another
version comes into service, two versions are loaded for a time:

| What | Version after the change |
|---|---|
| A later task of an open execution, and a retry of its task | the version that the execution started with |
| A new execution: by hand, by a schedule, a trigger or a reactor | the new version |
| Triggers, computation graphs and reactors | the new version |

The edges, the trigger rules, the retry policy and the time limit of an open
execution are those of its version too. A graph that a task invokes
(`invokes=`) is part of the task, so it stays with the old version.

The rule is the same for an execution that is paused or that waits for days,
when more versions come into service, after a restart of the server, and when
the load of the new version fails.

On an agent fleet, an agent gets the code of the version of each task from the
server, and each version has its own worker process. A server that runs tasks
itself (`--single-trust`), and an embedded runner, keep the tasks of the old
version in the process:

- An old version is unloaded when no open execution uses it. The reconciler
  looks at this in each pass.
- The process keeps at most 16 old versions for each tenant. Over that limit,
  the version that no task used for the longest time is unloaded. The limit is
  on the memory, not on the executions: when a task needs an unloaded version,
  the server loads it again from the registry, and the task waits for the load.
  After a restart, an old version loads in the same way.
- A process does not close a Rust library that it opened. So the libraries of
  all versions that it loaded stay in its address space until a restart. On
  macOS, a process can load a
  [limited number of versions](../packaging/#a-library-is-loaded-once-and-never-closed).
- Each version of a Python package keeps its own modules. An `import` of a
  module of the package gets the module of the version of the task, at the top
  of a module and inside a function, also a relative import. The process keeps
  the files of a version as long as its tasks. So a function can be the first to
  import a module, and it reads the data files of its own version.
- The same is true for a module next to the package folder, such as
  `workflow/helpers.py`. It is of one version of one package. Two packages, also
  of two tenants, can each have a module of that name, and each gets its own.
  An installed library with that name comes before the module.
- `importlib.import_module` and `pickle` read the module table of the
  interpreter (`sys.modules`). It has the modules of the version in service.
  So a task of an old version that uses one of the two for a module of its
  package gets the version in service. When two packages have a module of one
  name, the table has the module of the package that loaded last. A vendored
  library with that name keeps its place in the table.
- An `import` statement does not find the modules of another package, also of
  another tenant. It fails with `ModuleNotFoundError`, or it finds an installed
  or vendored library with that name. `importlib.import_module` has no such
  limit: it can give a package the modules of another package in the process.
- A vendored library has one version for the process: the one that was imported
  first.

`cloacinactl daemon` keeps no record of the version of an execution. There, a
later task runs the version that is loaded.

### A change of the crate name

The full name of an embedded task contains the name of its crate:
`public::<crate>::<workflow>::<task>`. An open execution keeps the names of its
start. A program built from the same code in a crate with a different name has
other task names, so it cannot continue the execution:

- A task that waits stays `NotStarted`. Its `wait_reason` is `task_not_loaded`,
  and the log has the same message at most one time each minute.
- A task that ran when the earlier program stopped, or that was `Ready`, fails
  with `Task not found`.

The execution stays open until you act. Before you change the crate name, let
the open executions end. For an execution that is open after the change, start
the program with the earlier crate name on the same database, or cancel the
execution. The same rule applies when you change the name of the workflow.

### A pause at a change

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

The transaction that creates an execution reads the pause. So a schedule, a
trigger or a reactor starts no execution after the pause, also when the pause
comes at the moment of the fire.
