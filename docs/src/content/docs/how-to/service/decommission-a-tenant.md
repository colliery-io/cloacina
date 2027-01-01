---
title: "Decommission a tenant"
description: "Safely remove a tenant from a running cloacina-server: revoke keys, drain runner, evict caches, remove agents, delete the tenant's rows, drop schema."
sidebar:
  order: 80
---

This procedure removes a tenant from a running `cloacina-server`. For the
model, see [Multi-tenancy](../../../explanation/service/multi-tenancy/#removing-a-tenant).

## Prerequisites

- An admin (`is_admin`) API key for the running `cloacina-server`.
- The name of the tenant to remove. The tenant name is the schema name.
- A `cloacinactl` profile for the server, with the admin key (see [Use CLI profiles](../use-cli-profiles/)).
- A tenant that the tenants file does not declare. The server refuses the
  delete of a declared tenant with `409 declared_in_tenants_file`. Take the
  tenant out of the file first. See
  [Declare Tenants in Git](../declare-tenants-in-git/#remove-a-tenant-a-pool-or-a-member).

:::caution
The delete is permanent. The server drops the schema with all its
workflow rows, execution history, schedules and credentials. You cannot
undo it.
:::

## Background

The `DELETE /v1/tenants/{schema_name}` route does five steps. It revokes the
API keys of the tenant, stops its runner and removes its database pool. Then
it removes its compiler and agents, and deletes its rows and its schema in
one transaction. Each step writes a structured audit event with its duration.
For each step, see the
[HTTP API Reference](../../../reference/http-api/#delete-v1tenantsschema_name).

Each step is idempotent. If a step fails, the earlier steps stay done, and a
second delete continues from the step that failed.

### What the delete removes, and what stays

In the shared schemas (`cloacina_global` and `public`), the server deletes
these rows of the tenant:

- its API keys, login sessions, WebSocket tickets and local accounts;
- its agent limit, desired count, pools and agent rows;
- its delivery outbox and reactor rows;
- its trusted keys, signing keys, builder keys, package signatures, trust grants and
  secrets;
- its settings and its package sources.

It drops the schema, the tenant user, the build role
(`"<tenant>$build$<database>"`) and the server role
(`"<tenant>$server$<database>"`). It also drops the roles `"<tenant>$build"` and
`"<tenant>$server"` of 0.15 or earlier when no other database uses them. A tenant
that you make again with the same name gets new roles, and nothing of the old
tenant. The server refuses a package that an old trusted key signed.

Roles belong to the PostgreSQL server, not to one database. `DROP DATABASE`
does not remove them. Before you drop a Cloacina database, delete each of its
tenants. If the database is already gone, see
[Remove the roles of a dropped database](#remove-the-roles-of-a-dropped-database).

These stay:

- The build role and the server role of the `public` tenant
  (`"public$build$<database>"`, `"public$server$<database>"`). To drop them
  after a `DROP DATABASE`, see
  [Remove the roles of a dropped database](#remove-the-roles-of-a-dropped-database).
- The audit rows. A new tenant with the same name does not see them.
  `GET /v1/audit?tenant={name}` (platform admin) gives all of them.
- The login throttle counters. They expire, and they give no access.
- On Kubernetes, the empty namespace `cloacina-tenant-<name>` with its label
  `cloacina.deployment`, and the ServiceAccounts that pools named. The server has no `delete` permission on
  them. It deletes the Deployments and NetworkPolicies of the tenant. It
  writes an empty value over the secrets in `cloacina-agent-key` and
  `cloacina-compiler-db`.

### How long an API key of the deleted tenant still works

The key stops at once on the server that runs the delete. Another server
clears its key cache when the revocation notice arrives. If its notice
listener lost its connection, the key works for 30 seconds at most (the
cache time to live). Another server stops its runner for the tenant at its next runner
pass (every 30 seconds).

### While a delete is not complete

- The server refuses the API keys of the tenant (401).
- `POST /v1/tenants` with the name returns 409 `tenant_exists`.
- A delete that stops in step 4 or 5 leaves no agents. If step 5 fails, the
  compiler of the tenant can come back while its build queue has work. The
  next delete removes it again.
- A delete of a tenant that does not exist returns `"removed"`.

## Steps

### 1. (Optional) Stop new work for the tenant

If you control the callers of the tenant, pause their cron schedules and
triggers. This prevents many 401 responses in the audit log.

### 2. Make sure that the tenant exists

```sh
cloacinactl --profile prod --json tenant list | jq -r '.[] | .name' | grep -F tenant_acme
```

If `grep` shows no output, the tenant does not exist with that name. Stop
here.

### 3. (Optional) Change the drain timeout

The default drain of 30 seconds is sufficient for most tenants. To let long
workflows end, restart the server with a larger
`--tenant-deletion-drain-timeout-s`:

```sh
cloacinactl server start --database-url "$DATABASE_URL" --tenant-deletion-drain-timeout-s 300
```

### 4. Send the delete

```sh
cloacinactl --profile prod tenant delete tenant_acme
```

The CLI asks for confirmation. To skip the question, add `--force`. The
server returns a JSON summary of the teardown:

```json
{
  "status": "removed",
  "schema_name": "tenant_acme",
  "revoked_keys": 3,
  "runner_evicted": true,
  "db_cache_evicted": true
}
```

`runner_evicted` and `db_cache_evicted` are `false` when the cache had no
entry for the tenant. Both values are a successful teardown.

### 5. Make sure that the teardown is complete

Search the server log for the teardown events:

```sh
journalctl -u cloacina-server --since "5 minutes ago" \
  | grep -E "tenant\.teardown\.(keys_revoked|runner_evicted|db_cache_evicted|fleet_removed|schema_dropped|completed|failed)"
```

A successful teardown writes one event for each step, and
`tenant.teardown.completed`. To check that the server dropped the schema, run
this as the admin user:

```sql
SELECT schema_name FROM information_schema.schemata
 WHERE schema_name = 'tenant_acme';
-- expect: 0 rows
```

## Recovery if the teardown stops

If the HTTP response is an error (4xx or 5xx), one or more steps failed. The
earlier steps stay done. Do these steps:

1. **Send the delete again.** `cloacinactl tenant delete <name> --force` is
   safe to do again. It continues from the step that failed.
2. **Read the audit log** to find the step that failed and the cause.
   These are common causes:
   - PostgreSQL refuses `DROP SCHEMA` (the admin user lost `CREATEROLE`).
   - A connection holds a lock in the schema of the tenant for more than
     15 seconds. For example, a `psql` session with an open transaction. The
     delete tries 3 times, so the short transactions of another server do not
     stop it.
   - The user of the tenant owns objects outside its schema. Remove them,
     then delete again.
3. **Last step**: drop the schema manually with `psql`. The caches of the
   server then keep old entries until the next restart. Thus, use the route
   when possible.

## Remove the roles of a dropped database

A database `cloacina` that you dropped leaves three roles for each tenant:
`acme`, `"acme$build$cloacina"` and `"acme$server$cloacina"`. A server on a new
database then refuses to create the tenant `acme`. The message tells that the
database user exists and the tenant does not.

On that server, delete the tenant. The delete drops the user, also when the
tenant has no schema. It drops the two other roles when the new database has the
name of the dropped one:

```sh
cloacinactl --profile prod tenant delete acme
cloacinactl --profile prod tenant create acme
```

PostgreSQL refuses to drop a user that a different database uses. The delete
then fails and changes no role.

With no server, or when the new database has a different name, run this as the
admin user of PostgreSQL. Put the name of the dropped database in the role names:

```sql
DROP ROLE IF EXISTS acme, "acme$build$cloacina", "acme$server$cloacina";
DROP ROLE IF EXISTS "public$build$cloacina", "public$server$cloacina";
```

A long name has a hash in place of the database. To find the roles that
stay, list them:

```sql
SELECT rolname FROM pg_roles WHERE rolname ~ '\$(build|server)(\$|$)' ORDER BY 1;
```

## Not in this guide

- **A backup of the tenant data.** To keep a copy, run
  `pg_dump --schema=tenant_acme` before the delete.
- **Many deletes.** The route removes one tenant at a time. Wait between
  deletes for the runner drain.
- **Moving workflows to a different tenant.** Upload the `.cloacina` files
  to the other tenant before the delete.

## See also

- [Multi-tenancy](../../../explanation/service/multi-tenancy/): the model behind this order.
- [HTTP API Reference](../../../reference/http-api/#delete-v1tenantsschema_name): the full route and the response fields.
- [Configure multi-tenant deployment](../configure-multi-tenant-deployment/): how to provision a tenant (the reverse of this procedure).
- [DatabaseAdmin API Reference](../../../reference/database-admin/): what step 5 calls.
