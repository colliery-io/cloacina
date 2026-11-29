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
[Multi-tenant isolation](../security-model/#multi-tenant-isolation).

A tenant's name is checked before it goes into SQL: 1 to 63 characters,
starting with a letter or `_`, letters, digits and `_` only, and not a
reserved name. See the
[Configuration Reference](../../../reference/configuration/#schema-naming-rules).

## Embedded and on the server

- **Embedded**, `DefaultRunner::with_schema(url, "acme")` creates the schema
  if it is missing, runs the migrations in it and scopes the runner's pool to
  it. The host application decides which runner serves which caller. Cloacina
  scopes the data; it does no authentication. `DatabaseAdmin::create_tenant`
  also makes a database user for the schema, so each tenant connects with its
  own credentials. See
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

- **At start.** The server lists the tenant schemas and makes a runner for
  each. After a restart every tenant's schedules fire again with no call.
- **Every 30 seconds.** The same pass runs again. A tenant made through
  another replica gets its runner here within that time. A runner whose
  schema is gone (the tenant was deleted through another replica) is
  stopped. A runner whose schema was dropped and made again under the same
  name is replaced: each runner records the oid of its schema, and the pass
  compares it.
- **On tenant create and on package upload**, the replica that serves the
  request makes the runner at once.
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

Each replica has a runner for each tenant, so each tenant has one scheduler
per replica. One replica takes each cron fire; see
[Horizontal Scaling](../horizontal-scaling/#api-server-replicas-shared-state-and-readiness).

## Builds and agents per tenant

- **Compiler.** A `cloacina-compiler` started with `--tenant-schema` builds
  only that tenant's packages, with a database role that reaches only that
  tenant's build tables. With the fleet compilers on, the server runs one
  per tenant. See
  [What a tenant's build can reach](../security-model/#what-a-tenants-build-can-reach).
- **Agents.** A tenant's tasks are registered under the tenant
  (`tenant::package::workflow::task`). That name sends them to the tenant's
  own agents, which fetch the package from the tenant's schema. An agent's
  key belongs to one tenant, and it gets that tenant's work only.
- **Agent limit.** A tenant's pool `default` grows only up to an agent
  limit: a platform default, or a value a platform admin sets for the
  tenant. A tenant cannot raise it. It bounds the number of agents, not CPU
  or memory. See
  [Capacity limits & autoscaling](../execution-agent-fleet/#capacity-limits--autoscaling).
- **Namespace.** With the Kubernetes actuator, a tenant's agents and
  compiler run in the tenant's own namespace, `cloacina-tenant-<t>`. `<t>`
  is the tenant name in lower case, each run of `_` made one `-`, a `-` at
  either end dropped, cut to 47 characters. So `team_a`, `Team_A` and
  `team__a` share one namespace, and tenant create refuses a name whose
  namespace is another tenant's (`409 tenant_namespace_taken`).
- **Operations view.** The operations stream shows a tenant key only its own
  build queue, reconciler, agents and graph health. A platform admin sees
  all of them.

## Removing a tenant

`DELETE /v1/tenants/{name}` runs these steps in order:

1. Revoke every key of the tenant and delete its WebSocket tickets. A
   revocation notice clears the key cache of every replica.
2. Stop the tenant's runner. It waits for running work up to
   `--tenant-deletion-drain-timeout-s` (default 30 s), then stops it.
3. Drop the tenant's cached database pool.
4. Under the fleet lock, remove the tenant's compiler and agents, and its
   limit, desired count, pools and agent rows.
5. In one transaction: delete the tenant's other rows of the global schema,
   write a `tenant.removed` audit row, drop the schema, then the database
   user. Each lock wait is limited to 5 s.

Each step is idempotent, and a failed step stops the delete. The route
answers `200` with `"status": "removed"` only when the schema and the user
are gone. If PostgreSQL refuses the drop (the user owns an object in another
schema, or a lock is held past 5 s), the route answers `500`, the schema and
the user stay, and the same `DELETE` finishes once the cause is gone. A
`DELETE` of a tenant that does not exist answers `200`.

A tenant is its name: there is no tenant table and no generation number. So
a tenant made again under the same name starts with no key, account, agent
limit, pool, agent or trusted key of the old one. The audit rows stay; the
new tenant's own audit reads start after its newest `tenant.removed` row. On
Kubernetes the namespace stays, emptied of the agents, their policies and the
agent key. See
[Decommission a Tenant](../../../how-to/service/decommission-a-tenant/).

## What tenancy does not isolate

- **Resources.** Tenants share the database instance: its CPU, buffers, WAL
  and locks. Agents of several tenants can share a node. One tenant can slow
  the others; the agent limit bounds only the number of agents.
- **A platform admin key.** It reaches every tenant.
- **Code with the server's credentials.** With `--single-trust`, tenant code
  runs in the server process and can reach what the server holds.

The full list, with the security reasons, is in the
[Security Model](../security-model/#multi-tenant-isolation).

## See also

- [Configure a Multi-Tenant Deployment](../../../how-to/service/configure-multi-tenant-deployment/)
- [Configure PostgreSQL Schema-Based Multi-Tenancy](../../../how-to/service/multi-tenant-setup/)
- [Back Up and Restore](../../../how-to/service/backup-and-restore/): one schema with `pg_dump --schema`.
- [Decommission a Tenant](../../../how-to/service/decommission-a-tenant/)
- [DatabaseAdmin API Reference](../../../reference/database-admin/)
