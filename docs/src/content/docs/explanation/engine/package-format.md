---
title: "Package Format"
description: "Why a .cloacina package is an archive of source, how a package is loaded, and how a new version replaces a running one"
sidebar:
  order: 20
---

A `.cloacina` package is a bzip2 tar archive of **source**, not of a compiled
binary: a `package.toml` manifest plus a Rust crate or a Python module tree
under `workflow/`. The layout, the manifest fields, the vendor rules and the
size limits are in [Package manifest](../../../reference/package-manifest/).

A package is an archive of one folder. The server and the compiler see no
other file of the machine of the author. Thus each crate that a Rust package
uses by `path` must be in the package folder. `cloacinactl package pack`
follows a symbolic link in the folder and puts a copy of its files in the
archive.

## Why source

An archive of source is the same for every platform. The compiler builds it
for each target platform of its settings, so one upload serves a fleet of mixed
platforms, and the binary is built against the interface crate of the server.
The cost is a build step on the server for each Rust upload, and a lock file
for Python dependencies so that the vendored set is the same on each build.

One package holds every platform. The server keeps one active version per
package name, so a package per platform is not a supported layout.

`package.toml` is the only manifest. What a package contains (its tasks,
triggers, reactors, graphs) is not in it: the loader learns it from the code,
through the FFI methods of a Rust package or the decorators of a Python
package. This is why triggers are declared in code, never in the manifest.

## How a package is loaded

1. The server receives the archive and the compiler builds it; the daemon reads
   it from its watch directory.
2. The loader reads `package.toml` and dispatches on `[metadata].language`.
3. **Rust**: the reconciler takes the artifact built for its platform, loads
   the cdylib, and calls its FFI methods to list tasks, triggers, reactors and
   graphs (see [Packages and the FFI boundary](../packaging/)).
   **Python**: the loader unpacks the vendored set of its platform, checks the
   Python version, and compares the vendored modules with the packages already
   in the process (a module that another package vendors at a different version
   fails the load). Then it adds `workflow/` and the vendor folder to
   `sys.path` and imports `entry_module`; the decorators register tasks and
   triggers as a side effect of import.
4. The tasks and triggers it found are registered, and the workflow can run.

Because the loader finds the contents by loading the code, registration must
happen at import or macro-expansion time: not behind
`if __name__ == "__main__"` and not inside a function body.

## New versions and running executions

An upload of a new version does not retire the one in service. The swap
happens when the new build succeeds; a failed build leaves the old version
running. A new version that builds and then fails to load does not stay in
service: the server goes back to the version that it had loaded, and writes
the reason on the version that failed (see
[Failures](../../service/reconciler-pipeline/#failures)).
`cloacinactl package activate <name> <version>` goes back to an earlier one
by hand.

An execution is pinned when it starts, to the loaded version whose workflow
made its task rows, and the scheduler reads the edges of that version for the
whole run. On the agent fleet, each later task is dispatched on that version,
with its retry policy, time limit, placement and dependency contexts. A version
stored without a task list or a metadata document uses the loaded version for
what it lacks. The in-process executor (single trust, or embedded with the
reconciler) keeps the tasks of the old version loaded until its executions end,
and runs each later task from them (see
[Executions that are open at a change](../workflow-versioning/#executions-that-are-open-at-a-change)).
In both executors, a task whose pinned version is gone fails.

## See also

- [Creating your first package](../../../how-to/service/creating-your-first-package/)
- [Packaging Python workflows](../../../how-to/embed/packaging-python-workflows/)
