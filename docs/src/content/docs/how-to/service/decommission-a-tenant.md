---
title: "Decommission a tenant"
description: "Safely remove a tenant from a running cloacina-server: revoke keys, drain runner, evict caches, remove agents, delete the tenant's rows, drop schema."
sidebar:
  order: 80
---

This procedure removes a tenant from a running `cloacina-server`. The server
closes the access of the tenant and lets the active work stop. It then
removes the cached connections, the agents and the rows of the tenant, and
drops the schema. The `DELETE /v1/tenants/{schema_name}` route of the server does all
the steps in order. A tenant that you make later with the same name has
nothing of the removed tenant.

For the model behind this order, see [Multi-tenancy](../../../explanation/service/multi-tenancy/).

## Prerequisites

- An admin (`is_admin`) API key for the running `cloacina-server`.
- The name of the tenant to remove. The tenant name is the schema name.
- A `cloacinactl` profile for the server, with the admin key (see [Use CLI profiles](../use-cli-profiles/)).
- A decision that you really want to delete this tenant.

:::caution
The delete is permanent. The server drops the schema with all its
workflow rows, execution history, schedules and credentials. You cannot
undo it.
:::

## Background

The `DELETE /v1/tenants/{schema_name}` route does five steps in order. Each
step writes a structured audit event with its duration.

1. **Revoke the API keys.** The server revokes each active API key of the
   tenant and deletes its WebSocket tickets. New requests for the tenant
   then fail. The server clears its own key cache and sends a revocation
   notice (PostgreSQL `NOTIFY cloacina_api_keys_revoked`). Each other server
   clears its key cache when the notice arrives.
2. **Stop the runner.** The server removes the `DefaultRunner` of the tenant
   from `TenantRunnerCache`. It waits for the runner to stop, for a maximum
   of `--tenant-deletion-drain-timeout-s` (default 30 seconds). The runner
   stops its scheduler loop. After the timeout, the server removes the
   runner and does not wait more. A task that ignores cancellation then
   fails on its next database write, after step 5 drops the schema.
3. **Remove the database pool.** The server removes the `Database` of the
   tenant from `TenantDatabaseCache`. This releases the connection pool of
   the tenant.
4. **Remove the compiler and the agents.** The server holds the fleet lock,
   so that no fleet tick starts an agent at the same time. It waits a
   maximum of 30 seconds for the lock. In this order, it:
   1. removes the compiler of the tenant, when the server runs one compiler
      for each tenant (see [Run cloacina-compiler in Production](../running-the-compiler/#how-many-compilers-a-deployment-runs));
   2. removes the agents of each pool;
   3. deletes the limit, the desired count, the pools and the agent rows of
      the tenant.
5. **Delete the rows and drop the schema.** `DatabaseAdmin::remove_tenant`
   does these in one transaction: it deletes the rows listed below, writes
   one `tenant.removed` audit row, and runs `DROP SCHEMA … CASCADE` and
   `DROP USER`. It also drops the build role (`"<tenant>$build"`) and the
   server role (`"<tenant>$server"`). Each lock wait in this transaction has
   a limit of 5 seconds. A URL that the compiler of the tenant used stops
   working here.

To remove the compiler in step 4, the server deletes the Deployment
`cloacina-compiler` and its NetworkPolicy in the namespace of the tenant. It
also writes an empty value over the Secret `cloacina-compiler-db`, when that
Secret exists. If this fails, the delete returns 500, and the server does
not drop the schema. A tenant that never had a compiler gets no Secret.

You can do each step again with no harm. If a step fails, the earlier steps
stay done. A second delete continues from the step that failed.

A later tenant with the same name gets new roles.

### What the delete removes, and what stays

In the admin schema, the server deletes these rows of the tenant:

- its API keys and their login sessions, its WebSocket tickets and its
  local accounts;
- its agent limit, desired count, pools and agent rows;
- its delivery outbox rows and reactor rows;
- under the `tenant_org_id` of the tenant: its trusted keys, signing keys,
  package signatures, trust grants and secrets.

A tenant that you make again with the same name has no account, key,
trusted key, pool or agent of the old tenant. The server refuses a package
that an old trusted key signed.

The audit rows of the tenant stay: they are the record. Step 5 writes one
`tenant.removed` row for the tenant. `GET /v1/tenants/{tenant_id}/audit`
gives only the rows after the newest `tenant.removed` of that name. Thus a
new tenant with that name does not see the old rows. `GET /v1/audit?tenant={name}`
(platform admin) gives all of them. The `tenant.delete` row of the route is
a platform row (it has no tenant).

The login throttle counters stay. They expire, and they give no access.

On Kubernetes, the namespace `cloacina-tenant-<name>` of the tenant stays,
empty. The server has no `delete` permission on namespaces. The actuator
deletes:

- the Deployment and the NetworkPolicy of each pool;
- the NetworkPolicy `cloacina-agent-fleet` of the tenant.

It also writes an empty value over the agent key in the Secret
`cloacina-agent-key` with a patch. The patch makes no Secret when there is
none. The ServiceAccounts that pools named stay, because the server has no
`delete` permission on them. With the Docker actuator, the server stops
each managed container of the tenant.

### How long an API key of the deleted tenant still works

- On the server that runs the delete: it stops working at step 1.
- On another server: it works until the revocation notice arrives.
- On a server that lost the connection of its notice listener: that server clears
  its cache when the listener connects again. In the worst case, its key
  cache accepts the key for a maximum of 30 seconds (the cache TTL, time
  to live).

Another server stops its runner for the tenant at its next runner pass
(every 30 seconds). It does this also when a user made a tenant with the
same name before that pass. It then makes a new runner for the new tenant.

### While a delete is not complete

- The server refuses the API keys of the tenant (401).
- `POST /v1/tenants` with the name returns 409 `tenant_exists` until step 5
  ends.
- A delete that stops in step 4 or 5 leaves no agents. After step 4, it
  also leaves no rows that start agents.
- Step 5 fails if a connection holds a lock for more than
  5 seconds, or the user of the tenant owns objects outside its schema. Then the compiler of
  the tenant can come back while its build queue has work. The next delete
  removes it again.
- A second `DELETE` completes the work. A delete of a tenant that does not
  exist returns `"removed"`.

### Tenants that an earlier server answered "removed" for

A server before CLOACINA-T-1068 returned `"removed"`, but it did not remove
the schema, the user or the rows. Such a tenant is still in the list. To
find these tenants, use `cloacinactl tenant list`, or
`SELECT nspname FROM pg_namespace` as the admin user. Delete each name
again with the current server. The delete removes the schema, the user and
the rows.

## Steps

### 1. (Optional) Stop new work for the tenant

If you control the callers of the tenant, pause their cron schedules and
triggers before the teardown. This step is not necessary, because step 1 of
the teardown revokes the API keys. But it keeps the audit log clean: it
prevents many 401 responses in the seconds before the revocation.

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
cloacinactl server stop
cloacinactl server start \
  --bind 127.0.0.1:8080 \
  --database-url "$DATABASE_URL" \
  --tenant-deletion-drain-timeout-s 300   # 5 minutes
```

For a fast teardown, keep the default or set a lower value. Tasks that
ignore cancellation then fail during their execution.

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

- `revoked_keys`: the number of API keys that step 1 revoked.
- `runner_evicted`, `db_cache_evicted`: `true` if the cache had an entry for
  the tenant. `false` if the cache had no entry. Both values are a
  successful teardown.

### 5. Make sure that the teardown is complete

**Look for the audit events.** Search the server log for the structured
teardown events:

```sh
journalctl -u cloacina-server --since "5 minutes ago" \
  | grep -E "tenant\.teardown\.(keys_revoked|runner_evicted|db_cache_evicted|fleet_removed|schema_dropped|completed|failed)"
```

A successful teardown writes six events: one for each step, and
`tenant.teardown.completed`. A failed teardown writes
`tenant.teardown.failed`.

**Make sure in PostgreSQL that the server dropped the schema.** In a `psql` session as
the admin user:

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
     5 seconds. For example, the runner of another server before its next
     runner pass.
   - The user of the tenant owns objects outside its schema. Remove them,
     then delete again.
   - The runner did not stop before the timeout, and the server removed it.
     The response then has `runner_evicted: true`, and the step has a long
     duration. This is not a failure.
3. **Last step**: drop the schema manually with `psql`. The caches of the
   server then keep old entries until the next restart. Thus, use the route
   when possible.

## Not in this guide

- **A backup of the tenant data.** To keep a copy, run
  `pg_dump --schema=tenant_acme` before the delete.
- **Many deletes at the same time.** The route removes one tenant at a time.
  To delete many tenants, get the names with `cloacinactl tenant list -o id`.
  Keep only the names to delete, then give each name to
  `cloacinactl tenant delete --force`. Wait between deletes for the runner
  drain.
- **Moving workflows to a different tenant.** Keep the `.cloacina` files that
  you uploaded. `cloacinactl package list` and `package inspect` show the
  packages and versions of the tenant. Upload the files to the other tenant
  before the delete.

## See also

- [Multi-tenancy](../../../explanation/service/multi-tenancy/): the model behind this order.
- [HTTP API Reference](../../../reference/http-api/#delete-v1tenantsschema_name): the full route and the response fields.
- [Configure multi-tenant deployment](../configure-multi-tenant-deployment/): how to provision a tenant (the reverse of this procedure).
- [DatabaseAdmin API Reference](../../../reference/database-admin/): what step 5 calls.
