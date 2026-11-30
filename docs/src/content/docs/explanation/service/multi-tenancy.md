---
title: "Multi-Tenancy Architecture"
description: "How a tenant is made: a PostgreSQL schema, a runner on every replica, a compiler and agents of its own; how a tenant is removed; and what tenancy does not isolate"
sidebar:
  order: 50
---

A tenant is a PostgreSQL schema and everything that works on it. The tenant
is the isolation boundary of `cloacina-server`: to keep two workloads apart,
give them two tenants. There is nothing finer: no permission on one workflow
inside a tenant.

## A tenant is a schema

Each tenant's tables (executions, tasks, schedules, packages, secrets, graph
state) are in a schema of the tenant's name. Every connection of a tenant's
pool runs `SET search_path TO <tenant>, public`; if that fails, the
connection is an error, never a connection to `public`. The server also
checks the search path after it is set.

So a query of Cloacina's own code reaches the tenant's tables with no
tenant filter in the SQL, and an index belongs to one tenant. The global
tables (keys, accounts, audit rows, the agent roster, the outbox, trusted
keys) are in a schema of their own, `cloacina_global`. The server's
connection of a tenant also takes the tenant's database role, which can
reach only that tenant's tables. See
[Multi-tenant isolation](../security-model/#multi-tenant-isolation). A
tenant's name is checked before it goes into SQL
([schema naming rules](../../../reference/configuration/#schema-naming-rules)).

## Embedded and on the server

- **Embedded**, `DefaultRunner::with_schema` scopes a runner to a schema;
  the host application decides which runner serves which caller. Cloacina
  scopes the data; it does no authentication. See
  [Configure PostgreSQL Schema-Based Multi-Tenancy](../../../how-to/service/multi-tenant-setup/).
- **On the server**, the server enforces the boundary: each API key belongs
  to one tenant, each request is checked against it, and each tenant has its
  own runner, compiler and agents (below).

Schemas need PostgreSQL. With SQLite, a separate database file per tenant is
the only separation.

## A tenant's runner is always live

A tenant's runner is that tenant's engine. Its reconciler loads the tenant's
packages and registers their schedules. Its schedulers fire the cron
schedules, poll the triggers and move the tenant's executions on. A tenant
with no runner runs nothing. So every replica keeps one runner for every
tenant:

- **At start**, for each tenant schema, so after a restart every tenant's
  schedules fire again with no call.
- **Every 30 seconds** the same pass runs again. It makes the runner of a
  tenant made through another replica, stops a runner whose schema is gone,
  and replaces a runner whose schema was dropped and made again under the
  same name (each runner records the oid of its schema).
- **On tenant create and on package upload**, at once on the replica that
  serves the request.
- **Never stopped to make room.** A runner stops only when its tenant is
  deleted, its schema is gone, or the server shuts down.
  `--tenant-runner-cache-size` (default 256) is a warning limit only.

The `public` tenant is served by the server's global runner.

**What a tenant costs on each replica.** Its connection pool holds at most 2
connections, shared by its runner and its API requests. Its runner runs the
task scheduler (every 100 ms), the cron and trigger scheduler, cron
recovery, the reconciler (every 5 s, `--reconcile-interval-s`) and the
stale-claim sweep (every 30 s). Size PostgreSQL's `max_connections` for at
least `replicas × (2 × tenants + 10)`; 10 is the pool of the global runner.
One replica takes each cron fire; see
[Horizontal Scaling](../horizontal-scaling/#api-server-replicas-shared-state-and-readiness).

## Builds and agents per tenant

- **Compiler.** A `cloacina-compiler` started with `--tenant-schema` builds
  only that tenant's packages, with a database role that reaches only that
  tenant's build tables. With the fleet compilers on, the server runs one
  per tenant. See
  [The build role of a tenant](../../../how-to/service/running-the-compiler/#the-build-role-of-a-tenant).
- **Agents.** A tenant's tasks are registered under the tenant
  (`tenant::package::workflow::task`), which sends them to the tenant's own
  agents. An agent's key belongs to one tenant, and it gets that tenant's
  work only.
- **Agent limit.** A tenant's pool `default` grows only up to an agent
  limit (a platform default, or a value a platform admin sets); a tenant
  cannot raise it. It bounds the
  number of agents, not CPU or memory. See
  [Capacity limits & autoscaling](../execution-agent-fleet/#capacity-limits--autoscaling).
- **Namespace.** With the Kubernetes actuator, a tenant's agents and
  compiler run in the tenant's own namespace, `cloacina-tenant-<t>`. Names
  that differ only in case or `_` runs share one namespace, so tenant create
  refuses the second (`409 tenant_namespace_taken`).

## Removing a tenant

`DELETE /v1/tenants/{name}` revokes the tenant's keys, drains and stops its
runner, removes its compiler and agents, then deletes its global rows and
drops its schema and database user in one transaction. Each step is
idempotent, a failed step stops the delete, and the same `DELETE` finishes
the job once the cause is gone. See
[Decommission a Tenant](../../../how-to/service/decommission-a-tenant/).

A tenant is its name: there is no tenant table and no generation number. So
a tenant made again under the same name starts with no key, account, agent
limit, pool, agent or trusted key of the old one. The audit rows stay; the
new tenant's own audit reads start after its newest `tenant.removed` row.

## What tenancy does not isolate

Tenants share the database instance and can share nodes, so one tenant can
slow the others. A platform admin key reaches every tenant. With
`--single-trust`, tenant code runs in the server process. See
[Multi-tenant isolation](../security-model/#multi-tenant-isolation).

## See also

- [Configure a Multi-Tenant Deployment](../../../how-to/service/configure-multi-tenant-deployment/)
- [Back Up and Restore](../../../how-to/service/backup-and-restore/): one schema with `pg_dump --schema`.
