---
title: "How to Configure a Multi-Tenant Deployment"
description: "Set up cloacina-server with a schema for each tenant, tenant API keys, and the operational caveats that you must know."
sidebar:
  order: 26
  label: "Configure a Multi-Tenant Deployment"
---

This guide shows how to provision a multi-tenant `cloacina-server`
deployment. It covers the bootstrap key, tenant creation, tenant API keys and
the isolation caveats that your design must include.

> **Prerequisites:**
> - `cloacina-server` with a PostgreSQL database. SQLite has one tenant
>   only. Multi-tenancy needs PostgreSQL schemas.
> - A platform admin API key: the bootstrap key from the first start, or a
>   different key with `is_admin=true`.

## Mental Model

For the architecture (a schema for each tenant, the `TenantDatabaseCache`,
the roles, and the reasons for each decision), see
[Multi-Tenancy Architecture](../../../explanation/service/multi-tenancy/).
This guide gives the operational procedure.

## Step 1: Get the Bootstrap Key

At the first start, `cloacina-server` writes the bootstrap admin key to
`<home>/bootstrap-key` with mode `0600`. The default home is `~/.cloacina`.
The flag `--home` or the variable `CLOACINA_HOME` changes it. The server never
writes the key to the log.

```bash
# Start the server (first time)
cloacinactl server start \
    --database-url 'postgres://cloacina:secret@localhost/cloacina' \
    --bind 127.0.0.1:8080

# In another terminal, read the key
ADMIN_KEY=$(cat ~/.cloacina/bootstrap-key)
```

You can also give your own bootstrap key at the first start. Use
`--bootstrap-key clk_yourkey...` or the `CLOACINA_BOOTSTRAP_KEY` environment
variable. At a subsequent start, the server does not run the bootstrap while
a live platform admin key exists. Each bootstrap writes the file again, over
an older file.

> **Keep the key as you keep a root password.** Put it in your secret
> manager. Then rotate it (caveat 5 below). The server cannot show the key
> again.

## Step 2: Create Tenants

For each tenant, the server makes a PostgreSQL schema, a database user and
the grants, and runs the migrations. It also starts the runner of the tenant.

```bash
cloacinactl tenant create acme \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"

cloacinactl tenant create globex \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"

cloacinactl tenant list \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
```

The response of `tenant create` gives the name, the database username and the
description. It does not give the database password. If you need the password
(for example, for direct database tools), set it yourself with
`tenant create --password <value>`. If you do not set it, the server makes a
random password.

## Step 3: Create Tenant API Keys

A tenant key can get to its own tenant only. Use tenant keys for application
clients. A platform admin key or an `admin` key of the tenant can create them.
With `--tenant <name>`, `key create` calls `POST /v1/tenants/{name}/keys`, and
the key belongs to that tenant.

```bash
# Create a write-role key for the CI/CD of acme
cloacinactl key create acme-ci \
    --role write \
    --tenant acme \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
# created key: clk_xxx...
# ID:          <key-id>
# tenant:      acme
# role:        write
# NOTE: this is the only time the secret will be shown. Save it now.

# Create a read-role key for the monitoring dashboards of acme
cloacinactl key create acme-monitor \
    --role read \
    --tenant acme \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
```

Roles:
- `read`: read workflows, executions, triggers, graphs and the fleet. No
  writes.
- `write`: all of `read`, and publish packages, run workflows, and operate
  triggers, reactors and accumulators.
- `admin`: all of `write`, and manage the keys, accounts, secrets and trusted
  keys of the tenant, and read its audit log. This role is not the same as
  `is_admin`, which gives access to all tenants.
- `agent`: an agent uses this role to register. It gives no other access.

## Step 4: Configure Client Profiles

Each tenant client gets its own profile in `~/.cloacina/config.toml`:

```toml
default_profile = "acme-prod"

[profiles.acme-prod]
server = "https://cloacina.example.com"
api_key = "env:ACME_PROD_KEY"
tenant = "acme"

[profiles.globex-prod]
server = "https://cloacina.example.com"
api_key = "file:/etc/cloacina/globex-prod.key"
tenant = "globex"

[profiles.admin]
server = "https://cloacina.example.com"
api_key = "env:CLOACINA_ADMIN_KEY"
```

To write a tenant profile with the CLI, add `--tenant`:

```bash
cloacinactl config profile set acme-prod https://cloacina.example.com \
  --api-key env:ACME_PROD_KEY --tenant acme
```

Each tenant command uses the tenant of the profile. `--tenant` on a command
replaces it. A profile with no tenant, such as `admin`, uses `public` unless
the command has `--tenant`. Keep the platform admin profile without a tenant:
with a tenant, `key create`, `key list` and `key revoke` call the routes of
that tenant, not the global routes.

```bash
cloacinactl --profile globex-prod workflow run nightly-etl

# Or override the profile for one command:
cloacinactl --server https://cloacina.example.com \
            --api-key env:ONE_OFF_KEY \
            --tenant acme \
            workflow list
```

The order of precedence is: the `--server`, `--api-key` and `--tenant` flags,
then the profile of `--profile`, then `default_profile`. See
[CLI Reference](../../../reference/cli/#global-flags).

## Step 5: Upload Packages for Each Tenant

A package belongs to the tenant that you upload it to:

```bash
# The workflows of acme go into the schema of acme
cloacinactl --profile acme-prod --tenant acme \
    package upload acme-etl-1.2.0.cloacina

# The workflows of globex are fully separate
cloacinactl --profile globex-prod --tenant globex \
    package upload globex-billing-3.0.0.cloacina
```

A tenant key can upload packages to its own tenant only. Each tenant has its
own reconciler. Thus the package loads and unloads of one tenant have no
effect on the other tenants.

## Operational Caveats

Make your deployment agree with these caveats. For the full list with the
implementation details, see
[HTTP API Reference → Operational Caveats](../../../reference/http-api/#operational-caveats).
This section gives a summary for deployment.

### 1. Each tenant has its own runner

Each tenant has its own `DefaultRunner`: its own scheduler loop, task executor
pool and database connection pool. The `TenantRunnerCache` holds the runner
from the server start until you delete the tenant. The executions of a tenant
go into the schema of that tenant, not into `public`.

**Settings that you can tune:**
- `--tenant-runner-cache-size` (`CLOACINA_TENANT_RUNNER_CACHE_SIZE`, default
  256): a warning limit on the number of tenant runners. Each tenant has a
  runner on each replica. The server stops no runner at the limit. Above the
  limit, the server logs a warning.
- Each tenant uses up to 2 database connections on each replica. Include
  these connections when you set `max_connections` in PostgreSQL.
- Cloacina does not isolate tenants on the same host from CPU and memory side
  channels. For this isolation, run a separate `cloacina-server` for each
  tenant. For most threat models, schema isolation is sufficient. See
  [Security Model](../../../explanation/service/security-model/#multi-tenant-isolation)
  for the trade-offs.

### 2. Tenant removal needs no restart

The `DELETE /v1/tenants/{name}` route removes a tenant in 5 steps:

1. Revoke the API keys and the WebSocket tickets of the tenant.
2. Remove the runner from `TenantRunnerCache`, with a limited drain time.
3. Remove the `Database` from `TenantDatabaseCache`.
4. Remove the compiler, the agents and the fleet rows of the tenant.
5. Remove the rows of the tenant in the admin schema, then the schema and the
   database user.

Each step is idempotent. If a step fails, send the request again. The
completed steps stay done.

**Setting:** `--tenant-deletion-drain-timeout-s`
(`CLOACINA_TENANT_DELETION_DRAIN_TIMEOUT_S`, default 30 seconds). After this
time, the server removes the runner. A task that ignored the cooperative
cancellation then gets an error at its next database write, after step 5
removes the schema. Increase the value for tenants with long-running
workflows. Decrease it for a fast removal of small tenants.

**See:** [Decommission a tenant](../decommission-a-tenant/) for the full
procedure.

### 3. The trigger list is tenant-scoped

`GET /v1/tenants/{id}/triggers` uses the tenant `Database` from
`TenantDatabaseCache`. Thus the query reads the schedules table in the schema
of the tenant, not a shared table.

### 4. `/metrics` has no authentication

By default, the server serves `/metrics` on the `--bind` listener with no
authentication. To keep it off the public listener, set `--metrics-bind`
(`CLOACINA_METRICS_BIND`, for example `0.0.0.0:9090`). The server then serves
`/metrics` only on that address, and the main listener answers `404`.

You can also block `/metrics` in a reverse proxy. Example Caddyfile:

```text
cloacina.example.com {
    @metrics_external {
        path /metrics
        not remote_ip 10.0.0.0/8 192.168.0.0/16
    }
    respond @metrics_external 403
    reverse_proxy localhost:8080
}
```

### 5. Rotate the bootstrap key

The bootstrap runs at a start when no live platform admin key exists. A live
platform admin key is a key with `is_admin = true` that has no revocation and
has not expired. Tenant keys do not stop the bootstrap.

**Rotate the bootstrap key after the first start.** Make a second platform
admin key, and put it in your secret manager. Then revoke the bootstrap key.
You do not need a restart.

```bash
cloacinactl key create ops-admin --platform-admin \
    --server http://127.0.0.1:8080 \
    --api-key "$ADMIN_KEY"
# created key: clk_xxx...
# ID:          <key-id>
# role:        admin
# platform admin: yes

NEW_ADMIN_KEY=clk_xxx...
cloacinactl key revoke <bootstrap-key-id> --force \
    --server http://127.0.0.1:8080 \
    --api-key "$NEW_ADMIN_KEY"
/bin/rm -f ~/.cloacina/bootstrap-key
```

The HTTP form is `POST /v1/auth/keys` with
`{"name": "ops-admin", "role": "admin", "platform_admin": true}`. Only a
platform admin key can call it. As the bootstrap key, the new key has no
tenant, the role `admin` and `is_admin = true`. It has no expiry.

The server does not revoke the last live platform admin key. The revoke
request gets `409 Conflict`. Thus make the new key first.

If you set the bootstrap key with `CLOACINA_BOOTSTRAP_KEY`, remove the
variable (or the Kubernetes Secret) after the first start. You cannot use a
revoked key value again. A recovery start with the old value fails, and the
log tells you to set a new value.

**If you lose all platform admin keys:** the recovery needs database access.
On the database, run:

```sql
UPDATE api_keys SET revoked_at = NOW()
WHERE is_admin = true AND revoked_at IS NULL;
```

Restart the server. No live platform admin key exists, so the bootstrap runs
again. It makes a new platform admin key from a new
`CLOACINA_BOOTSTRAP_KEY` value, or it generates a key. It writes the key to
`<home>/bootstrap-key`. Tenant keys continue to work. Rotate the new key as
above.

> **Do not run `DELETE FROM api_keys` directly.** Other rows can refer to key
> rows. To start a new bootstrap, it is sufficient to set `revoked_at`.

## Verification

After you provision the tenants, do a check of the isolation:

```bash
# A tenant key cannot get to a different tenant
cloacinactl --profile acme-prod --tenant globex workflow list
# → 403 Forbidden

# A tenant key cannot create tenants
cloacinactl --profile acme-prod tenant create new-tenant
# → 403 Forbidden

# A platform admin key can do both
cloacinactl --profile admin tenant list
cloacinactl --profile admin --tenant globex workflow list
# both succeed
```

## Related

- [Multi-Tenancy Architecture](../../../explanation/service/multi-tenancy/): the design of schema isolation.
- [HTTP API Reference](../../../reference/http-api/): the tenant and key endpoints, and the full list of operational caveats.
- [Production Deployment](../production-deployment/): Transport Layer Security (TLS) termination and the reverse proxy.
- [Multi-Tenant Setup](../../embed/multi-tenant-setup/): multi-tenancy in embedded mode with `DefaultRunner::with_schema`.
