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

> **When to use this:** to roll back a deployment, to replace a package with
> a new version, to remove a workflow of a tenant, or to recover from a
> failed load.

## Prerequisites

- A running `cloacina-server` (or `cloacinactl daemon`) that has loaded the
  package.
- Server mode: an API key with the admin or write role in the tenant that
  owns the package. Daemon mode: access to the files of the daemon.
- The package name or its UUID.

## Background

In server mode, `cloacinactl package delete` removes the rows and the stored
archives of the package version from the database. The command does not
unload the package itself. The reconciler of the tenant compares its loaded
packages with the database every 5 seconds (server flag `--reconcile-interval-s`). It then unloads each package
that is not in the database. In daemon mode, the reconciler does the same
for the files in the watch directory.

The reconciler unloads a package in this order (see the
[reconciler explanation](../../../explanation/service/reconciler-pipeline/)):

1. It removes the workflows of the package.
2. It removes the trigger-less computation graphs.
3. It unbinds each reactor-bound computation graph from its reactor.
4. It stops the reactors that the package owns (in the scheduler and in the
   `Runtime`; see [Reactor Lifecycle](../../../explanation/service/reconciler-pipeline/)).
5. It removes the custom poll triggers and the cron schedules.
6. It removes the tasks and closes the package library.

If the reconciler cannot stop a reactor, it writes the error to the server
log. It keeps a record of the parts that stay loaded, and tries again on each pass.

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
(default 500 ms). Make sure that the unload is complete:

```bash
cloacinactl --tenant my_tenant graph list
# The graphs of the package are not in the list.

cloacinactl --tenant my_tenant trigger list
# The triggers of the package are not in the list.
```

If `graph list` still shows a graph of the package, the unload is not
complete. See [Recover from a partial unload](#recover-from-a-partial-unload).

## Recipe 2: Unload a package whose reactor has subscribers in another package

Package **A** owns a reactor `R`. Package **B** has a computation graph
`bar` that has a binding to `R`. If you delete A first, the reconciler cannot
stop `R`. It writes this error to the server log:

```text
Failed to unload package <id>: ... package 'A' owns reactor 'R' which has bound
subscribers from another package: reactor 'R' has 1 bound subscriber(s): ["bar"];
unbind them first; unload subscribers first
```

This is the bound-subscriber guard. The reconciler does not stop a reactor
that has live subscribers in another package. If it did, the graph of B
would have no input. The reconciler removes the other parts of A, keeps `R`
running, and tries again on each pass.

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
`R` and completes the unload of A.

The reconciler does **not** unload the subscriber packages for you. It
shows the error, so that an operator can decide: unload the subscribers, or
upload the publisher again.

## Recipe 3: Replace a package in place

To deploy a new version of a package:

```bash
# Server mode: upload the new version.
cloacinactl --tenant my_tenant package upload my-package-1.0.1.cloacina

# Daemon mode: put the new file in the watch directory.
mv my-package-1.0.1.cloacina ~/.cloacina/packages/
```

In server mode, the old version stays active while the compiler builds the
new one. The server changes to the new version when the build is
successful. If the build fails, the old version stays active.
`cloacinactl package versions my-package` then shows the failed version and
its error. With the agent fleet, an execution that runs ends on the version
that it started with. New executions use the new version.

At the change, the reconciler unloads the old version and loads the new one
in one pass. This is not an atomic swap: for a short time, no version takes
new requests on that server. To prevent downtime, run two `cloacina-server`
instances behind a load balancer and change one at a time.

To go back to an earlier version without a rebuild:

```bash
cloacinactl --tenant my_tenant package versions my-package
cloacinactl --tenant my_tenant package activate my-package 1.0.0
```

## Common Errors

### `reactor 'X' has N bound subscriber(s): [...]; unbind them first`

The bound-subscriber guard did not stop a reactor, because a computation
graph is still bound to it. The error has this format:

```text
reactor 'price_reactor' has 2 bound subscriber(s): ["analyzer_v1", "aggregator"]; unbind them first
```

**Resolution**: find the subscribers in the error, and unload the packages
that own them. The reconciler then completes the unload on its next pass.
See [Recipe 2](#recipe-2-unload-a-package-whose-reactor-has-subscribers-in-another-package).

### `reactor 'X' not loaded`

The scheduler does not have the reactor. Possible causes:

- The publisher package did not load. Look in the server log for load
  errors of the publisher.
- The reconciler unloaded the publisher already. Look at `cloacinactl graph list`.
- The reactor name has a typing error. Reactor names are case-sensitive.

During an unload, the reconciler treats this error as a clean no-op, and
removes the reactor constructor from the `Runtime`. You do not need to do
anything. During a load (a subscriber that loads before its publisher),
wait for the publisher to load, or upload the publisher again.

### `Failed to unload package <id>: <reason>`

The reconciler could not unload a package. It tries again on each pass.
Find the cause in the reason. For a load error, look for the cause in the
server log. These are common causes of a load error:

- The manifest is not valid.
- The library does not export the expected FFI (foreign function
  interface) methods.
- The server runs with `--require-signatures`, and the signature does not
  verify.

## Recover from a partial unload

An unload can stop part of the way, for example when the database is not
available for a short time. To recover:

1. **Wait for the next pass.** The reconciler keeps the parts that it did
   not unload, and tries again every 5 seconds. You do not need to delete
   the package again.

2. **Look at the runtime state.** Make sure that each step is complete:

   ```bash
   # Workflows
   cloacinactl --tenant my_tenant workflow list
   # Computation graphs
   cloacinactl --tenant my_tenant graph list
   # Accumulators of the reactors
   cloacinactl --tenant my_tenant graph accumulators
   # Custom poll triggers and cron schedules
   cloacinactl --tenant my_tenant trigger list
   ```

3. **If one trigger stays**, look at it and pause it:

   ```bash
   cloacinactl --tenant my_tenant trigger inspect <trigger-name>
   cloacinactl --tenant my_tenant trigger pause <trigger-name>
   ```

4. **As a last step, restart the server.** At start, the reconciler loads
   the packages from the database again. The database is the source of
   truth, so the server drops the old state in memory.

   To remove a full tenant, use the `DELETE /v1/tenants/{schema_name}`
   route. It removes the runner and the database pool of the tenant from
   their caches before it drops the schema. A restart is necessary only
   when a change outside the route (for example, a schema change in `psql`)
   leaves old state in the caches. See
   [Decommission a Tenant](../decommission-a-tenant/).

## Verification Checklist

After each unload, make sure that the teardown is complete:

- [ ] `cloacinactl workflow list` does not show the workflows of the
  package.
- [ ] `cloacinactl graph list` does not show the computation graphs of the
  package.
- [ ] `cloacinactl graph accumulators` does not show the accumulators of the
  package. They go when the reconciler stops the reactor (step 4 of the
  unload).
- [ ] `cloacinactl trigger list` does not show the custom poll triggers or
  the cron triggers of the package.
- [ ] The server log shows no `Failed to unload package` error for the
  package after the delete.

## Related

- [Reconciler Pipeline](../../../explanation/service/reconciler-pipeline/): the full order and the reasons for it.
- [Reactor Lifecycle](../../../explanation/service/reconciler-pipeline/): the two layers of reactor teardown.
- [Configure a Multi-Tenant Deployment](../configure-multi-tenant-deployment/): unloads in a multi-tenant deployment.
- [HTTP API Reference](../../../reference/http-api/): the package delete endpoint.
