---
title: "Compatibility Promise"
description: "What a patch, a minor and a major release of Cloacina may change, the schema rule, which agent and client versions a server accepts, the upgrade order, and why the upgrade to 0.13.0 is a full stop."
sidebar:
  order: 17
---

This page tells what each release of Cloacina keeps from the release before
it, and what an operator does to upgrade. For the steps, see
[Upgrading the server](../../how-to/service/production-deployment/#upgrading-the-server).
On Kubernetes, see [Upgrades](../../how-to/service/deploying-to-kubernetes/#upgrades).
The [release gate](../../contributing/release-gate/) checks each release
against this page.

## Version numbers

| Release | May change |
|---|---|
| A patch (0.13.1 to 0.13.2) | Fixes, and a change that `CHANGELOG.md` names: a break under `### Changed (breaking)`, with the step the user does, and a migration under `### Upgrade notes`. A patch with no such entry needs no step: replace the images. |
| A minor (0.13 to 0.14) | Anything. `CHANGELOG.md` lists each break under `### Changed (breaking)`, with the step the user does. It lists each migration under `### Upgrade notes`. |
| A major | Cloacina is 0.x and has had no major. At 1.0, the minor takes the patch rule and the major takes the minor rule. |

- Upgrade one minor at a time: from any patch of one minor to any patch of
  the next minor. You can skip patches in a minor.
- Read the upgrade notes of each release, patch or minor. The release gate
  fails a release that does not name a change it lists.

## The database schema

- **Forward only.** No release reverts a migration. There is no downgrade.
  To go back, restore the backup from before the upgrade.
- **The previous minor keeps working.** After each migration of a minor, the
  server of the minor before it still works on the new schema. A column or
  table that the previous minor uses goes away one minor later.
- **An older server refuses a newer schema.** Each schema records the release
  that last migrated it. A server one minor behind the schema starts with no
  migration. A server more than one minor behind, or of another major, does
  not start. Its error names the two releases. For the table of cases, see
  [Schema versions](../../how-to/service/production-deployment/#schema-versions).
- **Only the server migrates.** An embedded runner and `cloacinactl daemon`
  also migrate, because each owns its database. The compiler runs no
  migration: it waits for the server.

## Version skew

| Part | Accepted by a server of minor N |
|---|---|
| Agents | Minor N up to the patch of the server, and minor N−1. The server refuses an older or a newer agent at register, with the two releases in the error. The agent waits, and its tasks wait for an agent that fits. See [Agent and server versions](../../how-to/service/deploy-an-execution-agent-fleet/#agent-and-server-versions). |
| `cloacinactl` and the SDKs | Minor N and minor N−1, never newer than the server. The server refuses no client because of its version. `cloacinactl` writes a warning one time when its minor is different. A client of minor N−1 gets the answers of minor N: `CHANGELOG.md` lists each changed answer under `### Changed (breaking)`. See [`x-cloacina-version`](../http-api/#server-release-x-cloacina-version). |
| Rust packages | Each package whose recorded plugin interface version an agent of the tenant can load. The server dispatches a package only to such an agent. If the agents of the tenant and pool load only another version, a task of a package in service waits until the compiler builds the package again. If that build does not give the new version, the task fails at once, with the reason and the step. It also fails at once when its execution uses a superseded version. If the pool has no live agent, the task waits. |
| Python packages | Any agent. A Python package is source and has no plugin interface version. The exception is a package with a bundled native provider: the provider is a library, so the row for Rust packages applies to the package. |

The plugin interface version changes only at a minor. The changelog names it
as `plugin_interface`. After such a minor, each team sets the pin of its
package to the new minor and publishes the package again. A package that
has a bundled native provider needs a release of that provider for the new minor.

## Upgrade order

1. Back up the database.
2. Scale the compilers to zero and stop package uploads.
3. Upgrade the servers. If you have two or more replicas, upgrade them one at
   a time.
4. Start the compilers of the new release.
5. Upgrade the agents. If the server starts the agents, it upgrades them in
   step 3. To keep them on the old release until the packages are ready, set
   `fleet.agentImage` (`CLOACINA_AGENT_IMAGE`) to the old image in step 3.
6. Upgrade `cloacinactl` and the SDKs.
7. If the changelog names a change of `plugin_interface`, publish the packages
   again.

This promise does not cover a compiler of the previous minor that runs during
the server upgrade. Step 2 stops such a compiler.

## The upgrade to 0.13.0 is a full stop

You cannot do a rolling upgrade from 0.12 to 0.13.0. Stop each server and
each compiler, then start 0.13.0. The service is down between the two.

The reasons:

- At its first start, 0.13.0 moves the global tables out of `public` into
  their own schema, `cloacina_global`. These tables hold the API keys,
  accounts, audit rows, agents, pools and the work packets of the agents. A
  0.12 server cannot run on this layout, and 0.12 has no schema check to stop
  it.
- The schema rule above starts in 0.13.0. No 0.12 server keeps it.

What changes, one time:

- The computation graph state of each named tenant starts empty: reactor
  state, accumulator checkpoints, boundaries and buffers, and recovery events.
  In 0.12, these rows were in `public` with no tenant, so the start cannot
  give them to their tenant. Each reactor and accumulator starts as at its
  first start. The graphs of `public` keep their state.
- The pending run-finished notices of `public` stay in
  `public.delivery_outbox`. If an alert webhook is set, the server sends them
  after the 0.13.0 start, as before.
- `public` now has its own connection pool next to the admin pool, so each
  replica opens more connections. Each named tenant keeps a pool of 2
  connections.

Agents of 0.12 are of the previous minor, so 0.13.0 accepts them. Upgrade
them after the servers, as in the upgrade order above.

The rolling upgrade promise starts with 0.13.0. It applies to the upgrade
from 0.13 to 0.14 and to each later upgrade.
