---
title: "How to Safely Unload a Package"
description: "Step-by-step recipe for unloading a .cloacina package without leaving stale registrations or dangling subscribers."
sidebar:
  order: 25
  label: "Safely Unload a Package"
---

This guide shows how to unload a packaged workflow (a `.cloacina` archive)
fully. It shows what to do when a reactor has subscribers in another
package, and how to recover when an unload stops part of the way.

## Prerequisites

- Server mode: an API key with the `write` or `admin` role in the tenant
  that owns the package. Daemon mode: access to the files of the daemon.

## Background

In server mode, `cloacinactl package delete` removes the rows and the stored
archives of the package version from the database. The command does not
unload the package itself. The reconciler of the tenant compares its loaded
packages with the database every 5 seconds (server flag `--reconcile-interval-s`). It then unloads each package
that is not in the database. In daemon mode, the reconciler does the same
for the files in the watch directory.

The reconciler unloads the workflows, graphs, reactors, triggers and tasks of
the package, then closes its library. For the order, see the
[reconciler explanation](../../../explanation/service/reconciler-pipeline/).
If the reconciler cannot stop a reactor, it writes the error to the server
log. It keeps a record of the parts that stay loaded, and tries again on
each pass.

## Recipe 1: Unload a standalone package

A standalone package owns its reactors and computation graphs. No other
package subscribes to them.

```bash
# server mode
cloacinactl --tenant my_tenant package delete my-package

# daemon mode: move or delete the .cloacina file
rm ~/.cloacina/packages/my-package-1.0.0.cloacina
```

`package delete` asks for confirmation when it runs in a terminal. To skip
the question, add `--force`.

The server refuses the delete with `409` in two cases:

- `package_building`: the compiler builds the package now. Delete it when
  the build ends.
- `package_in_use`: an execution that has not ended uses this version.

In daemon mode, the file watcher reacts after `watcher_debounce_ms`
(default 500 ms). Then [check the unload](#check-the-unload).

## Recipe 2: Unload a package whose reactor has subscribers in another package

Package **A** owns a reactor `R`. Package **B** has a computation graph
`bar` that has a binding to `R`. If you delete A first, the reconciler cannot
stop `R`. It writes this error to the server log:

```text
Failed to unload package <id>: ... package 'A' owns reactor 'R' which has bound
subscribers from another package: reactor 'R' has 1 bound subscriber(s): ["bar"];
unload subscribers first
```

This is the bound-subscriber guard: if the reconciler stopped `R`, the graph
of B would have no input. The reconciler removes the other parts of A, keeps
`R` running, and tries again on each pass. It does **not** unload the
subscriber packages for you.

To prevent this error, unload the subscribers first:

```bash
# 1. Find the subscribers (the graphs that are bound to R).
cloacinactl --tenant my_tenant graph list

# 2. Delete the subscriber package.
cloacinactl --tenant my_tenant package delete package-b

# 3. Make sure that no graph is bound to R. The list is empty.
curl -s "$SERVER/v1/health/reactors" -H "Authorization: Bearer $KEY" \
  | jq '.items[] | select(.name == "R") | .bound_graphs'
# []

# 4. Delete the publisher package.
cloacinactl --tenant my_tenant package delete package-a
```

If you deleted A first, delete B. On its next pass, the reconciler stops
`R` and completes the unload of A. Or upload A again.

## Recipe 3: Replace a package in place

To deploy a new version of a package:

```bash
# Server mode: upload the new version.
cloacinactl --tenant my_tenant package upload my-package-1.0.1.cloacina

# Daemon mode: put the new file in the watch directory.
mv my-package-1.0.1.cloacina ~/.cloacina/packages/
```

In server mode, the old version stays active until the build of the new one
succeeds. If the build fails, `cloacinactl package versions my-package`
shows the failed version and its error. An open execution ends on the version
that it started with, also when it is paused at the change. You do not have to
wait for the executions to end before you upload. For the full rule, see
[Executions that are open at a change](../../../explanation/engine/workflow-versioning/#executions-that-are-open-at-a-change).

At the change, the reconciler unloads the old version and loads the new one
in one pass. This is not an atomic swap: for a short time, no version takes
new requests on that server. To prevent downtime, run two servers behind a
load balancer. A cron fire in that time runs after the load, by the catch-up
policy of its trigger. A paused trigger stays paused in the new version.

A new version can build and then fail to load. The server then goes back
to the old version in the same pass. The old version is in service again,
with its triggers and schedules. `cloacinactl package versions my-package`
shows the old version as `active`, and the new one as `superseded` with the
reason:

```text
VERSION      STATE        BUILD       ID        UPLOADED                   SOURCE
1.0.1        superseded   success     5f0c9a1e  2026-01-12T09:30:00Z       -
  reason: version 1.0.1 did not load: <error>; the server went back to version 1.0.0
1.0.0        active       success     b7d2e4c3  2026-01-10T14:00:00Z       -
```

Fix the package and upload it with a new version number. For the full
rule, see [Failures](../../../explanation/service/reconciler-pipeline/#failures).

To go back to an earlier version without a rebuild:

```bash
cloacinactl --tenant my_tenant package versions my-package
cloacinactl --tenant my_tenant package activate my-package 1.0.0
```

## Other errors

- `reactor 'X' not loaded`: the scheduler does not have the reactor. During
  an unload, the reconciler treats this as a clean no-op. During a load (a
  subscriber that loads before its publisher), wait for the publisher to
  load, or upload the publisher again. Reactor names are case-sensitive.
- `Failed to unload package <id>: <reason>`: the reconciler tries again on
  each pass. Find the cause in the reason and in the server log.

## Recover from a partial unload

An unload can stop part of the way, for example when the database is not
available for a short time. To recover:

1. **Wait for the next pass.** The reconciler keeps the parts that it did
   not unload, and tries again every 5 seconds. You do not need to delete
   the package again.

2. **Check the state** with the commands of [Check the unload](#check-the-unload).

3. **If one trigger stays**, look at it and pause it:

   ```bash
   cloacinactl --tenant my_tenant trigger inspect <trigger-name>
   cloacinactl --tenant my_tenant trigger pause <trigger-name>
   ```

4. **As a last step, restart the server.** At start, the reconciler loads
   the packages from the database again. The database is the source of
   truth, so the server drops the old state in memory.

   To remove a full tenant, see [Decommission a Tenant](../decommission-a-tenant/).

## Check the unload

```bash
cloacinactl --tenant my_tenant workflow list        # no workflow of the package
cloacinactl --tenant my_tenant graph list           # no graph of the package
cloacinactl --tenant my_tenant graph accumulators   # no accumulator of the package
cloacinactl --tenant my_tenant trigger list         # no trigger of the package
```

The server log shows no `Failed to unload package` error for the package
after the delete.

## Related

- [Reconciler Pipeline](../../../explanation/service/reconciler-pipeline/): the full order and the reasons for it.
- [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/): unloads in a multi-tenant deployment.
- [HTTP API Reference](../../../reference/http-api/): the package delete endpoint.
