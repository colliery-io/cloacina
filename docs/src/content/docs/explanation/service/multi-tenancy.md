---
title: "Multi-Tenancy Architecture"
description: "How a tenant is made: a PostgreSQL schema, a runner on every replica, build Jobs and agents of its own; how a tenant is removed; and what tenancy does not isolate"
sidebar:
  order: 50
---

A tenant is a PostgreSQL schema and everything that works on it. The tenant
is the isolation boundary of `cloacina-server`: to keep two workloads apart,
give them two tenants. There is nothing finer: no permission on one workflow
inside a tenant.

## The containers of a tenant

The diagram shows what one tenant has on a server with the `kubernetes`
actuator. For all containers and the systems around them, see
[The system](../../engine/architecture-overview/#the-system).

```mermaid
C4Container
    title Containers of one tenant

    System_Ext(agent_key, "cloacina-agent-key", "A Kubernetes Secret. Holds the API key of the agents of the tenant.")
    System_Ext(tenant_env, "cloacina-tenant-env", "A Kubernetes Secret. Holds the variables that the providers of the tenant read.")

    System_Boundary(cloacina, "Cloacina") {
        Container(server, "cloacina-server", "Rust, axum", "The HTTP and WebSocket API, a runner for each tenant, and the fleet control loops.")
        Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")
        Container(compiler, "cloacina-compiler --build-id", "Rust, cargo, uv", "Builds one package of the tenant in a Job, then ends.")
        ContainerDb(cloacina_global, "cloacina_global", "PostgreSQL schema", "Holds the keys, the agent roster and the delivery outbox of all tenants.")
        ContainerDb(tenant_schema, "Tenant schema", "PostgreSQL schema", "Holds the executions, the packages and the secrets of one tenant.")
    }

    Rel(server, agent_key, "Writes the agent key", "Kubernetes API")
    Rel(agent, agent_key, "Gets CLOACINA_API_KEY", "secretKeyRef")
    Rel(agent, tenant_env, "Gets the variables of the tenant", "envFrom")
    Rel(agent, server, "Gets the work of its tenant", "HTTP, WebSocket")
    Rel(server, cloacina_global, "Uses the admin pool", "SQL")
    Rel(server, tenant_schema, "Uses the server role", "SQL")
    Rel(compiler, tenant_schema, "Uses the build role", "SQL")

    UpdateRelStyle(server, agent_key, $offsetX="20", $offsetY="-90")
    UpdateRelStyle(agent, agent_key, $offsetX="-14", $offsetY="-90")
    UpdateRelStyle(agent, tenant_env, $offsetX="50", $offsetY="-90")
    UpdateRelStyle(agent, server, $offsetX="-40", $offsetY="-100")
    UpdateRelStyle(server, cloacina_global, $offsetX="30")
    UpdateRelStyle(compiler, tenant_schema, $offsetX="50")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The two schemas are in the one database container of the system diagrams.
The two Secrets, the agents and the build Jobs are in the Kubernetes namespace
of the tenant, `cloacina-tenant-<tenant>`. The server makes the namespace and
the Secret `cloacina-agent-key`. The deployment team makes the Secret
`cloacina-tenant-env`: the server gives each agent an optional reference to
it, and does not read it. See
[Provider credentials come from the environment](../secrets/#provider-credentials-come-from-the-environment).
The `docker` actuator gives an agent its key as a variable, and has no Secret
of the tenant.

## A tenant is a schema

Each tenant's tables (executions, tasks, schedules, packages, secrets, graph
state) are in a schema of the tenant's name. Every connection of a tenant's
pool runs `SET search_path TO <tenant>, public`; if that fails, the
connection is an error, never a connection to `public`. PostgreSQL accepts
that statement for a schema that does not exist, or that the role cannot
use, and then finds each table in `public`. So each pool also reads the
search path after it is set: when the tenant's schema is not first, the
connection is an error that names the schema, and no query runs. This holds
in each process that opens a tenant's schema: the server, the compiler,
`cloacinactl` and an embedded runner.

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
  [Configure PostgreSQL Schema-Based Multi-Tenancy](../../../how-to/embed/multi-tenant-setup/).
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
  tenant's build tables. With the fleet compilers on, the server starts one
  Job for each build of the tenant, in the tenant's namespace. See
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
  build Jobs run in the tenant's own namespace, `cloacina-tenant-<t>`. Names
  that differ only in case or `_` runs share one namespace, so tenant create
  refuses the second (`409 tenant_namespace_taken`). A label on the
  namespace names the deployment that it belongs to, and another deployment in
  the cluster changes nothing in it. See
  [Two deployments in one cluster](../../../how-to/service/deploying-to-kubernetes/#two-deployments-in-one-cluster).

## How the server keeps tenants apart

The diagram shows the parts of `cloacina-server` that keep the data and the
agents of a tenant apart from those of other tenants.

```mermaid
C4Component
    title Components of tenant isolation

    Container(agent, "cloacina-agent", "Rust", "Runs the tasks, polls and reactors of one tenant in worker processes.")

    Container_Boundary(server, "cloacina-server") {
        Component(agent_registry, "AgentRegistry", "Rust", "Keeps the agent roster, and selects for a task an agent of the tenant of the task.")
        Component(database_admin, "DatabaseAdmin", "Rust, diesel", "Makes and removes the schema and the roles of a tenant.")
        Component(tenant_database_cache, "TenantDatabaseCache", "Rust, deadpool", "Keeps one pool of 2 connections for each tenant.")
    }

    Container_Boundary(db, "Database") {
        ComponentDb(tenant_schema, "Tenant schema", "PostgreSQL schema", "Holds the tables of one tenant.")
        ComponentDb(server_role, "Server role", "PostgreSQL role", "Reaches only the tables of its tenant schema.")
    }

    Rel(agent, agent_registry, "Registers with the key of its tenant", "HTTP")
    Rel(database_admin, tenant_schema, "Makes and migrates", "SQL")
    Rel(database_admin, server_role, "Makes and grants", "SQL")
    Rel(tenant_database_cache, tenant_schema, "Sets the search_path", "SQL")
    Rel(tenant_database_cache, server_role, "Runs SET ROLE at each checkout", "SQL")

    UpdateRelStyle(agent, agent_registry, $offsetX="20", $offsetY="-70")
    UpdateRelStyle(database_admin, tenant_schema, $offsetX="-110")
    UpdateRelStyle(database_admin, server_role, $offsetX="10")
    UpdateRelStyle(tenant_database_cache, tenant_schema, $offsetX="40", $offsetY="-70")
    UpdateRelStyle(tenant_database_cache, server_role, $offsetX="70")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

The server role of a tenant has the name `<tenant>$server$<database>`. It cannot log
in: each connection of the pool connects as the admin user and then takes
the role. The runner of a tenant (`TenantRunnerCache`) and the API requests
for the tenant use this pool. An agent has no database connection. Its key belongs to one
tenant, and the registry gives a task only to an agent whose tenant is the
tenant of the task. The actuator gives the agents of a tenant a key of
that tenant only. The diagram does not show the build role
`<tenant>$build$<database>`, which `DatabaseAdmin` also makes.

## Removing a tenant

`DELETE /v1/tenants/{name}` revokes the tenant's keys, drains and stops its
runner, removes its builds and agents, then deletes its global rows and
drops its schema and database user in one transaction. Each step is
idempotent, a failed step stops the delete, and the same `DELETE` finishes
the job once the cause is gone. See
[Decommission a Tenant](../../../how-to/service/decommission-a-tenant/).

A tenant is its name: there is no tenant table and no generation number. So
a tenant made again under the same name starts with no key, account, agent
limit, pool, agent or trusted key of the old one. The audit rows stay; the
new tenant's own audit reads start after its newest `tenant.removed` row.

## Tenants declared in a file

A platform admin can make tenants through the API, or declare them in a
tenants file that the server reads (`--tenants-file`). The file holds the
agent limit, the pools, the pool Secrets, the workflow secrets and the
members of each tenant. The server makes the database match it, and refuses
an API write to what the file declares (`409 declared_in_tenants_file`). A
tenant that the file does not declare stays API-managed. The server never
deletes a tenant or a pool that the file stops to list. See
[Declare Tenants in Git](../../../how-to/service/declare-tenants-in-git/)
and the [Tenants File reference](../../../reference/tenants-file/).

## What tenancy does not isolate

Tenants share the database instance and can share nodes, so one tenant can
slow the others. A platform admin key reaches every tenant. With
`--single-trust`, tenant code runs in the server process. See
[Multi-tenant isolation](../security-model/#multi-tenant-isolation).

## One PostgreSQL server for each deployment

Give each Cloacina deployment a PostgreSQL server of its own when you can. A
PostgreSQL server here is one instance with all its databases. The replicas of
one deployment share one database, so the rule does not touch them.

A PostgreSQL role belongs to the server, not to one database. The names of
the build role and the server role hold the database, for example
`acme$build$cloacina_staging`. Thus two deployments with two databases on one
PostgreSQL server share neither of them. Each deployment can have its own
admin user. A build login of one database opens no table of the other, and a
new build password in one deployment does not change the other.

Two limits stay:

- **A tenant name is in use one time only.** Each tenant has a database user
  with its name, and this name does not hold the database. The second
  deployment cannot create a tenant `acme` when the first one has it. Staging
  with the tenant names of production needs a PostgreSQL server of its own.
- **The roles of 0.15 stay after an upgrade.** A server of 0.15 or earlier
  makes `<tenant>$build` and `<tenant>$server`, with no database in the name.
  All Cloacina databases of the PostgreSQL server share them. An upgrade
  leaves them with their rights, for a rolling upgrade and a way back. Until
  they are gone, the old build login opens the build tables of each of these
  databases. The upgrade notes in the
  [changelog](https://github.com/colliery-io/cloacina/blob/main/CHANGELOG.md)
  have the statements that remove them.

### When a database gets a different name

The server asks the database for its name at each start, and stores nothing.
For `public` and each tenant, it makes the two roles of that name. Then it
takes the rights in this database away from the roles that hold a different
database name, and drops each of them that no other database uses.

- **A renamed database** gets new roles at the next start. A build password
  that you set by hand must be set again.
- **A copy on the same PostgreSQL server** (`CREATE DATABASE ... TEMPLATE`,
  or a restore under a different name) holds the rights of the roles of the
  original. Until a server starts on the copy, the build login of the
  original opens the build tables of the copy. The start changes nothing in
  the original.

Embedded use has the same limit for a schema that `DatabaseAdmin` makes: see
[Give each tenant its own database user](../../../how-to/embed/multi-tenant-setup/#give-each-tenant-its-own-database-user).

## See also

- [Configure a Multi-Tenant Deployment](../../../how-to/service/configure-multi-tenant-deployment/)
- [Declare Tenants in Git](../../../how-to/service/declare-tenants-in-git/)
- [Back Up and Restore](../../../how-to/service/backup-and-restore/): one schema with `pg_dump --schema`.
